//! papples: fondos de pantalla con imágenes y vídeos.

mod ajustes;
mod cuadros;
mod demonio;
mod gl;
mod hypr;
mod idioma;
mod imagen;
mod orden;
mod pase;

use ajustes::Ajustes;
use idioma::t;
use serde_json::{Map, Value, json};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

/// Volver a lanzarlo daría lo mismo.
pub const NO_INSISTIR: i32 = 3;

fn texto_de_ayuda() -> &'static str {
    t(
        "\
papples set [<monitor>] <ruta> [<monitor> <ruta>...]
      pone imágenes o vídeos; sin monitor, o con `all`, en todos
      --transition none|random|fade|grow|outer|wipe|wave|left|slide|zoom|ripple|ink|hex|blinds|pixelate|dissolve|clock
      --duration <segundos>
      --focus center|left|right|top|bottom|<x>,<y>   qué parte se queda al recortar (x, y: de 0 a 100)
papples slideshow [<monitor>] <carpeta> [--every 30m] [--random]   cambia de fondo cada cierto tiempo
      --keep   deja el que se ve hasta el primer cambio
papples slideshow stop [<monitor>]                                 y se queda el que se ve
papples next [<monitor>]      pasa al siguiente del pase
papples test [<monitor>]      repite la transición con el fondo actual
papples pause | resume        detiene o sigue los vídeos
papples config [<opción> [<valor>]]   desenfoque, sombra y movimiento; sin nada, enseña lo que hay
papples status                qué se ve en cada monitor (JSON)
papples quit
papples daemon                el proceso que dibuja; `set` lo inicia si hace falta",
        "\
papples set [<monitor>] <path> [<monitor> <path>...]
      shows images or videos; without a monitor, or with `all`, on every one
      --transition none|random|fade|grow|outer|wipe|wave|left|slide|zoom|ripple|ink|hex|blinds|pixelate|dissolve|clock
      --duration <seconds>
      --focus center|left|right|top|bottom|<x>,<y>   which part to keep when cropping (x, y: 0 to 100)
papples slideshow [<monitor>] <folder> [--every 30m] [--random]    changes the wallpaper every so often
      --keep   leaves the current one until the first change
papples slideshow stop [<monitor>]                                 keeping the one on screen
papples next [<monitor>]      moves on to the next one of the slideshow
papples test [<monitor>]      plays the transition again with the current wallpaper
papples pause | resume        stops or continues the videos
papples config [<option> [<value>]]   blur, dim and movement; on its own, shows the current values
papples status                what each monitor shows (JSON)
papples quit
papples daemon                the process that draws; `set` starts it when needed",
    )
}

fn foco(texto: &str) -> Option<[f32; 2]> {
    Some(match texto {
        "center" => [0.5, 0.5],
        "left" => [0.0, 0.5],
        "right" => [1.0, 0.5],
        "top" => [0.5, 0.0],
        "bottom" => [0.5, 1.0],
        _ => {
            let (x, y) = texto.split_once(',')?;
            let n = |v: &str| v.trim().parse::<f32>().ok().filter(|n| (0.0..=100.0).contains(n)).map(|n| n / 100.0);
            [n(x)?, n(y)?]
        }
    })
}

fn main() -> ExitCode {
    let mut sueltos = Vec::new();
    let (mut paso, mut dura, mut centro) = ("grow".to_owned(), 1.3, [0.5, 0.5]);
    let (mut cada, mut azar, mut queda) = (Duration::from_secs(1800), false, false);
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--transition" => match a.next() {
                Some(p) if p == "none" || gl::Paso::de_nombre(&p).is_some() => paso = p,
                _ => return ayuda(),
            },
            "--duration" => match a.next().and_then(|d| d.parse::<f64>().ok()).filter(|d| d.is_finite()) {
                Some(d) => dura = d,
                None => return ayuda(),
            },
            "--focus" => match a.next().as_deref().and_then(foco) {
                Some(f) => centro = f,
                None => return ayuda(),
            },
            "--every" => match a.next().as_deref().and_then(pase::tiempo) {
                Some(c) => cada = c,
                None => return ayuda(),
            },
            "--random" => azar = true,
            "--keep" => queda = true,
            "--help" | "-h" | "help" if sueltos.is_empty() => {
                println!("{}", texto_de_ayuda());
                return ExitCode::SUCCESS;
            }
            _ => sueltos.push(x),
        }
    }
    let Some(que) = sueltos.first().cloned() else { return ayuda() };
    let resto = &sueltos[1..];
    match (que.as_str(), resto.len()) {
        ("--draw", 0) => {
            let codigo = demonio::correr();
            // SAFETY: sale sin más. Un vídeo puede estar usando la tarjeta en su hilo, y esperar a que el
            // controlador se recoja a la vez acabaría a veces en una caída, y en otro lanzamiento.
            unsafe { libc::_exit(codigo) }
        }
        // El segundo nombre es el que usan los lockles y loggles anteriores.
        ("--frames" | "--cuadros", 4) => {
            let numero = |i: usize| resto[i].parse::<f64>().ok().filter(|n| (0.0..=16384.0).contains(n));
            let (Some(ancho), Some(alto), Some(desde)) = (numero(1), numero(2), numero(3)) else { return ayuda() };
            let r = cuadros::servir(resto[0].as_ref(), (ancho as u32, alto as u32), desde);
            if let Err(e) = &r {
                eprintln!("papples: --frames: {e}");
            }
            // SAFETY: como en `--draw`.
            unsafe { libc::_exit(r.is_err() as i32) }
        }
        ("daemon", 0) => vigilar(),
        ("set", n) if n == 1 || (n > 0 && n % 2 == 0) => {
            let mut fondos = Map::new();
            let pares = if n == 1 { vec![(orden::TODOS, &resto[0])] } else { resto.chunks(2).map(|p| (p[0].as_str(), &p[1])).collect() };
            for (monitor, ruta) in pares {
                match std::fs::canonicalize(ruta) {
                    Ok(r) => fondos.insert(monitor.to_owned(), json!(r)),
                    Err(e) => return falla(&format!("{ruta}: {e}")),
                };
            }
            avisar_de_nombres(fondos.keys());
            let orden = json!({ "order": "set", "wallpapers": fondos, "focus": centro, "transition": paso, "duration": dura });
            responder(orden::mandar(&orden).or_else(|_| iniciar(&orden)))
        }
        ("slideshow", 1 | 2) if resto[0] == "stop" => responder(orden::mandar(&json!({ "order": "slideshow-stop", "monitor": resto.get(1) }))),
        ("slideshow", n @ (1 | 2)) => {
            let (monitor, carpeta) = if n == 1 { (orden::TODOS, &resto[0]) } else { (resto[0].as_str(), &resto[1]) };
            let ruta = match std::fs::canonicalize(carpeta) {
                Ok(r) if r.is_dir() => r,
                Ok(_) => return falla(&format!("{carpeta}: {}", t("no es una carpeta", "not a folder"))),
                Err(e) => return falla(&format!("{carpeta}: {e}")),
            };
            avisar_de_nombres([monitor.to_owned()].iter());
            let orden = json!({ "order": "slideshow", "monitor": monitor, "folder": ruta, "every": cada.as_secs_f64(), "random": azar, "keep": queda,
                "transition": paso, "duration": dura });
            responder(orden::mandar(&orden).or_else(|_| iniciar(&orden)))
        }
        ("next", 0 | 1) => responder(orden::mandar(&json!({ "order": "next", "monitor": resto.first() }))),
        ("test", 0 | 1) => {
            responder(orden::mandar(&json!({ "order": "test", "monitor": resto.first(), "transition": paso, "duration": dura })))
        }
        ("config", 0..=2) => configurar(resto),
        ("status", 0) => match orden::mandar(&json!({ "order": "status" })) {
            Ok(v) => {
                println!("{v}");
                ExitCode::SUCCESS
            }
            Err(e) => responder(Err(e)),
        },
        ("pause" | "resume" | "quit", 0) => responder(orden::mandar(&json!({ "order": que }))),
        _ => ayuda(),
    }
}

fn ayuda() -> ExitCode {
    eprintln!("{}", texto_de_ayuda());
    ExitCode::FAILURE
}

fn falla(que: &str) -> ExitCode {
    eprintln!("papples: {que}");
    ExitCode::FAILURE
}

/// Un nombre mal escrito no es un fallo (puede ser un monitor que ahora no está), pero conviene saberlo.
fn avisar_de_nombres<'a>(nombres: impl Iterator<Item = &'a String>) {
    let Ok(v) = orden::mandar(&json!({ "order": "status" })) else { return };
    let Some(hay) = v["monitors"].as_object().filter(|m| !m.is_empty()) else { return };
    for n in nombres.filter(|n| *n != orden::TODOS && !hay.contains_key(*n)) {
        let hay: Vec<&str> = hay.keys().map(String::as_str).collect();
        eprintln!("papples: {n}: {} ({})", t("ese monitor no está conectado; hay", "that monitor is not connected; there is"), hay.join(", "));
    }
}

fn configurar(resto: &[String]) -> ExitCode {
    let mut ajustes = Ajustes::leer();
    match resto {
        [] => {
            for n in ajustes::NOMBRES {
                println!("{:<19} {}", format!("{n} = {}", ajustes.valor(n).unwrap_or_default()), Ajustes::explica(n));
            }
        }
        [n] => match ajustes.valor(n) {
            Some(v) => println!("{v}"),
            None => return falla(&format!("{}: {n}", t("opción desconocida", "unknown option"))),
        },
        [n, v, ..] => {
            if let Err(e) = ajustes.poner(n, v).and_then(|()| ajustes.guardar()) {
                return falla(&e);
            }
            // Si no está funcionando, lo leerá al empezar.
            let _ = orden::mandar(&json!({ "order": "config" }));
        }
    }
    ExitCode::SUCCESS
}

fn responder(r: Result<Value, String>) -> ExitCode {
    match r {
        Ok(v) if v["ok"] == true => {
            // Es un aviso y no un fallo: papples sigue en marcha, y con el fondo que hubiera.
            for que in v["failed"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                eprintln!("papples: {}: {que}", t("no se pudo poner", "could not be shown"));
            }
            ExitCode::SUCCESS
        }
        Ok(v) => {
            eprintln!("papples: {}", v["error"].as_str().unwrap_or(t("respuesta desconocida", "unknown answer")));
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("papples: {} ({e})", t("no está funcionando o no responde", "not running or not answering"));
            ExitCode::FAILURE
        }
    }
}

/// Lanza el proceso aparte y le repite la orden hasta que conteste.
fn iniciar(orden: &Value) -> Result<Value, String> {
    let programa = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut c = Command::new(programa);
    c.arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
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
        match Command::new(&programa).arg("--draw").status().map(|e| e.code()) {
            Ok(Some(0)) => return ExitCode::SUCCESS,
            Ok(Some(NO_INSISTIR)) | Err(_) => return ExitCode::FAILURE,
            Ok(codigo) => eprintln!("papples: {} ({codigo:?})", t("se cayó, se lanza de nuevo", "it crashed, starting it again")),
        }
        caidas = if inicio.elapsed() < Duration::from_secs(10) { caidas + 1 } else { 1 };
        if caidas >= 5 {
            return ExitCode::FAILURE;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}
