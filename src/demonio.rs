//! El proceso que dibuja los fondos: una superficie por monitor, debajo de todo.
//!
//! Un fondo nuevo se prepara mientras se sigue viendo el anterior, y los de una misma orden empiezan
//! a la vez. De un vídeo se muestra enseguida su primer cuadro guardado, y mpv sigue desde ahí.

use crate::gl::{self, Gl, Lienzo, Paso, Textura};
use crate::hypr;
use crate::imagen;
use crate::orden::{self, Orden};
use calloop::channel::{self, Sender};
use calloop::generic::Generic;
use calloop::ping::{self, Ping};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, Interest, Mode, PostAction};
use image::RgbaImage;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region};
use smithay_client_toolkit::output::{OutputHandler, OutputInfo, OutputState};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState, SimpleGlobal};
use smithay_client_toolkit::registry_handlers;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};
use papples::video::{Encargo, Video};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_surface};
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};

/// Con un cuadro listo y sin que el monitor lo pida durante este tiempo, nadie está viendo el fondo.
const TAPADO: Duration = Duration::from_millis(700);
const REVISION: Duration = Duration::from_millis(500);

/// Un vídeo abierto; los monitores con el mismo archivo y la misma medida lo comparten.
struct Pelicula {
    ruta: PathBuf,
    medida: (u32, u32),
    video: RefCell<Video>,
    primero: RefCell<Option<Textura>>,
}

#[derive(Clone)]
enum Fuente {
    Imagen(Rc<Textura>),
    Video(Rc<Pelicula>),
}

impl Fuente {
    fn textura(&self) -> Option<glow::Texture> {
        match self {
            Self::Imagen(t) => Some(t.id),
            Self::Video(p) => p.video.borrow().textura().or(p.primero.borrow().as_ref().map(|t| t.id)),
        }
    }

    fn es(&self, p: &Rc<Pelicula>) -> bool {
        matches!(self, Self::Video(q) if Rc::ptr_eq(p, q))
    }
}

#[derive(Clone, Copy)]
struct Cambio {
    paso: Paso,
    dura: f32,
}

struct Capa {
    salida: wl_output::WlOutput,
    nombre: String,
    capa: LayerSurface,
    vista: Option<wp_viewport::WpViewport>,
    medida: (u32, u32),
    lienzo: Option<Lienzo>,
    ruta: Option<PathBuf>,
    actual: Option<Fuente>,
    previa: Option<Fuente>,
    cambio: Option<(Cambio, Instant)>,
    despues: Option<(Fuente, Cambio)>,
    esperando: Option<Instant>,
    sucia: bool,
}

/// Los fondos de una orden, hasta que estén todos.
struct Lote {
    numero: u64,
    cambio: Option<Cambio>,
    faltan: Vec<(String, PathBuf)>,
    listas: Vec<(String, PathBuf, Fuente)>,
}

enum Llegada {
    Imagen { lote: u64, monitor: String, medida: (u32, u32), imagen: Result<RgbaImage, String> },
    /// El primer cuadro de un vídeo que ya se vio antes.
    Cuadro { ruta: PathBuf, medida: (u32, u32), imagen: RgbaImage },
}

struct App {
    qh: QueueHandle<Self>,
    registro: RegistryState,
    salidas: OutputState,
    compositor: CompositorState,
    shell: LayerShell,
    viewporter: SimpleGlobal<wp_viewporter::WpViewporter, 1>,
    gl: Gl,
    capas: Vec<Capa>,
    peliculas: Vec<Weak<Pelicula>>,
    lotes: Vec<Lote>,
    numero: u64,
    /// Lo que se pidió para cada monitor, también para los que ahora no están.
    pedidos: BTreeMap<String, PathBuf>,
    negro: Rc<Textura>,
    pausa: bool,
    bloqueada: bool,
    tapados: Vec<String>,
    llegadas: Sender<Llegada>,
    ping: Ping,
    fin: Option<i32>,
}

pub fn correr() -> i32 {
    // Los vídeos piden y sueltan cientos de megas desde muchos hilos; sin esto se quedan en el proceso.
    // SAFETY: solo ajusta el asignador, antes de que haya otros hilos.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 128 * 1024);
    }
    let Ok(conexion) = Connection::connect_to_env() else {
        eprintln!("papples: no hay una sesión de Wayland");
        return crate::NO_INSISTIR;
    };
    let escucha = match orden::escuchar() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("papples: {e}");
            return crate::NO_INSISTIR;
        }
    };
    match arrancar(conexion, escucha) {
        Ok(codigo) => codigo,
        Err(e) => {
            eprintln!("papples: {e}");
            crate::NO_INSISTIR
        }
    }
}

fn arrancar(conexion: Connection, escucha: UnixListener) -> Result<i32, String> {
    let (globales, cola) = registry_queue_init(&conexion).map_err(|e| e.to_string())?;
    let qh: QueueHandle<App> = cola.handle();
    let mut eventos: EventLoop<App> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let bucle = eventos.handle();
    let (llegadas, recibir) = channel::channel();
    let (ping, fuente_ping) = ping::make_ping().map_err(|e| e.to_string())?;
    let gl = Gl::nuevo(&conexion)?;
    let negro = Rc::new(gl.textura(&[0, 0, 0, 255], 1, 1));
    let mut app = App {
        registro: RegistryState::new(&globales),
        salidas: OutputState::new(&globales, &qh),
        compositor: CompositorState::bind(&globales, &qh).map_err(|e| e.to_string())?,
        shell: LayerShell::bind(&globales, &qh).map_err(|_| "este compositor no tiene wlr-layer-shell")?,
        viewporter: SimpleGlobal::bind(&globales, &qh).map_err(|e| e.to_string())?,
        qh,
        gl,
        capas: Vec::new(),
        peliculas: Vec::new(),
        lotes: Vec::new(),
        numero: 0,
        pedidos: orden::recordados(),
        negro,
        pausa: false,
        bloqueada: false,
        tapados: hypr::tapados(),
        llegadas,
        ping,
        fin: None,
    };
    WaylandSource::new(conexion, cola).insert(bucle.clone()).map_err(|e| e.to_string())?;
    let error = |e: &dyn std::fmt::Display| format!("bucle de eventos: {e}");
    bucle
        .insert_source(recibir, |e, _, app: &mut App| {
            if let channel::Event::Msg(l) = e {
                app.llega(l);
            }
        })
        .map_err(|e| error(&e))?;
    bucle.insert_source(fuente_ping, |_, _, app: &mut App| app.atender_videos()).map_err(|e| error(&e))?;
    bucle
        .insert_source(Generic::new(escucha, Interest::READ, Mode::Level), |_, escucha, app: &mut App| {
            while let Ok((mut conexion, _)) = escucha.accept() {
                app.conversar(&mut conexion);
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| error(&e))?;
    bucle
        .insert_source(Timer::from_duration(REVISION), |_, _, app: &mut App| {
            // Solo se pregunta si hay algún vídeo.
            app.bloqueada = app.peliculas.iter().any(|p| p.strong_count() > 0) && hypr::bloqueada();
            app.revisar_pausas();
            TimeoutAction::ToDuration(REVISION)
        })
        .map_err(|e| error(&e))?;
    if let Some(s) = hypr::sucesos() {
        bucle
            .insert_source(Generic::new(s, Interest::READ, Mode::Level), |_, s, app: &mut App| {
                match hypr::leer_sucesos(s) {
                    Some(true) => {
                        app.tapados = hypr::tapados();
                        app.revisar_pausas();
                    }
                    Some(false) => {}
                    None => return Ok(PostAction::Remove),
                }
                Ok(PostAction::Continue)
            })
            .map_err(|e| error(&e))?;
    }
    while app.fin.is_none() {
        if let Err(e) = eventos.dispatch(None, &mut app) {
            eprintln!("papples: se perdió la conexión con el compositor: {e}");
            return Ok(crate::NO_INSISTIR);
        }
    }
    Ok(app.fin.unwrap_or(0))
}

impl App {
    // ---- órdenes

    fn conversar(&mut self, conexion: &mut std::os::unix::net::UnixStream) {
        // Quien escribe es `papples`, que manda todo de una vez; el límite es por si se conecta otra cosa.
        let _ = conexion.set_nonblocking(false);
        let _ = conexion.set_read_timeout(Some(Duration::from_millis(200)));
        let _ = conexion.set_write_timeout(Some(Duration::from_millis(200)));
        let mut texto = String::new();
        if conexion.take(64 * 1024).read_to_string(&mut texto).is_err() {
            return;
        }
        let respuesta = match Orden::de_texto(&texto) {
            Ok(o) => self.obedecer(o),
            Err(e) => serde_json::json!({ "ok": false, "error": e }),
        };
        let _ = conexion.write_all(respuesta.to_string().as_bytes());
    }

    fn obedecer(&mut self, orden: Orden) -> serde_json::Value {
        match orden {
            Orden::Poner { fondos, paso, dura } => {
                for (m, r) in &fondos {
                    self.pedidos.insert(m.clone(), r.clone());
                }
                orden::recordar(&self.pedidos);
                self.poner(fondos, paso.map(|paso| Cambio { paso, dura }));
            }
            Orden::Probar { monitor, paso, dura } => {
                for c in self.capas.iter_mut().filter(|c| monitor.as_ref().is_none_or(|m| *m == c.nombre)) {
                    // Si ya se estaba probando, lo que toca enseñar es lo que venía después del negro.
                    let fondo = c.despues.take().map(|(f, _)| f).or(c.actual.clone());
                    if let Some(fondo) = fondo {
                        c.mostrar(Fuente::Imagen(self.negro.clone()), Some(Cambio { paso: Paso::Fundido, dura: 0.35 }));
                        // Sin transición, un cambio que no dura nada.
                        c.despues = Some((fondo, paso.map_or(Cambio { paso: Paso::Fundido, dura: 0.0 }, |paso| Cambio { paso, dura })));
                    }
                }
                self.redibujar();
            }
            Orden::Pausar(si) => {
                self.pausa = si;
                self.revisar_pausas();
            }
            Orden::Salir => self.fin = Some(0),
            Orden::Estado => return self.estado(),
        }
        serde_json::json!({ "ok": true })
    }

    fn estado(&self) -> serde_json::Value {
        let capas: serde_json::Map<_, _> = self
            .capas
            .iter()
            .map(|c| {
                let mut v = serde_json::json!({ "ruta": c.ruta, "medida": [c.medida.0, c.medida.1], "cambiando": c.cambio.is_some() });
                if let Some(Fuente::Video(p)) = &c.actual {
                    let video = p.video.borrow();
                    let d = video.datos();
                    v["video"] = serde_json::json!({
                        "segundo": d.segundo,
                        "pausado": d.pausado,
                        "decodifica": d.decodifica,
                        "perdidos": d.perdidos,
                        "error": video.fallo(),
                    });
                }
                (c.nombre.clone(), v)
            })
            .collect();
        serde_json::json!({ "ok": true, "monitores": capas, "pausa": self.pausa })
    }

    // ---- preparar fondos

    fn poner(&mut self, fondos: Vec<(String, PathBuf)>, cambio: Option<Cambio>) {
        // Lo que estuviera a medias para estos monitores ya no hace falta.
        for l in &mut self.lotes {
            l.faltan.retain(|(m, _)| !fondos.iter().any(|(n, _)| n == m));
            l.listas.retain(|(m, _, _)| !fondos.iter().any(|(n, _)| n == m));
        }
        self.numero += 1;
        let mut lote = Lote { numero: self.numero, cambio, faltan: Vec::new(), listas: Vec::new() };
        for (monitor, ruta) in fondos {
            // Un monitor que no está o aún no tiene medida toma su fondo al aparecer, de `pedidos`.
            let Some(c) = self.capas.iter().find(|c| c.nombre == monitor && c.medida.0 > 0) else { continue };
            let medida = c.medida;
            if imagen::es_video(&ruta) {
                match self.pelicula(&ruta, medida) {
                    Ok(p) => {
                        let fuente = Fuente::Video(p);
                        if fuente.textura().is_some() {
                            lote.listas.push((monitor, ruta, fuente));
                        } else {
                            lote.listas.push((monitor.clone(), ruta.clone(), fuente));
                            lote.faltan.push((monitor, ruta));
                        }
                    }
                    Err(e) => eprintln!("papples: {}: {e}", ruta.display()),
                }
            } else {
                let (enviar, numero) = (self.llegadas.clone(), self.numero);
                lote.faltan.push((monitor.clone(), ruta.clone()));
                std::thread::spawn(move || {
                    let imagen = imagen::abrir(&ruta, medida.0, medida.1);
                    let _ = enviar.send(Llegada::Imagen { lote: numero, monitor, medida, imagen });
                });
            }
        }
        self.lotes.push(lote);
        self.estrenar();
    }

    fn pelicula(&mut self, ruta: &Path, medida: (u32, u32)) -> Result<Rc<Pelicula>, String> {
        self.peliculas.retain(|p| p.strong_count() > 0);
        if let Some(p) = self.peliculas.iter().filter_map(Weak::upgrade).find(|p| p.ruta == ruta && p.medida == medida) {
            return Ok(p);
        }
        if !ruta.is_file() {
            return Err("no existe".into());
        }
        // El primer cuadro guardado llega en unos 25 ms; mpv, en unos 250.
        let guardado = imagen::archivo(ruta, medida.0, medida.1).filter(|a| a.is_file());
        if let Some(archivo) = guardado.clone() {
            let (enviar, ruta) = (self.llegadas.clone(), ruta.to_owned());
            std::thread::spawn(move || {
                if let Some(imagen) = imagen::primer_cuadro(&archivo, medida.0, medida.1) {
                    let _ = enviar.send(Llegada::Cuadro { ruta, medida, imagen });
                }
            });
        }
        let ping = self.ping.clone();
        let suya = ruta.to_owned();
        let encargo = Encargo {
            ruta: ruta.to_owned(),
            ancho: medida.0,
            alto: medida.1,
            desde: 0.0,
            buscar: gl::buscar,
            activar: Box::new(self.gl.compartido()?),
            avisar: Box::new(move || ping.ping()),
            primero: guardado.is_none().then(|| -> Box<dyn FnOnce(Vec<u8>) + Send> {
                Box::new(move |pixeles| {
                    std::thread::spawn(move || imagen::guardar_cuadro(&suya, medida.0, medida.1, pixeles));
                })
            }),
        };
        let video = RefCell::new(Video::nuevo(self.gl.gl.clone(), encargo));
        let p = Rc::new(Pelicula { ruta: ruta.to_owned(), medida, video, primero: RefCell::new(None) });
        self.peliculas.push(Rc::downgrade(&p));
        Ok(p)
    }

    fn llega(&mut self, l: Llegada) {
        let (lote, monitor, medida, imagen) = match l {
            Llegada::Imagen { lote, monitor, medida, imagen } => (lote, monitor, medida, imagen),
            Llegada::Cuadro { ruta, medida, imagen } => {
                let Some(p) = self.peliculas.iter().filter_map(Weak::upgrade).find(|p| p.ruta == ruta && p.medida == medida) else { return };
                if p.video.borrow().textura().is_none() {
                    self.gl.suelto();
                    *p.primero.borrow_mut() = Some(self.gl.textura(&imagen, medida.0, medida.1));
                    self.lista(&p, None);
                    self.estrenar();
                }
                return;
            }
        };
        let Some(l) = self.lotes.iter_mut().find(|l| l.numero == lote) else { return };
        let Some(i) = l.faltan.iter().position(|(m, _)| *m == monitor) else { return };
        let (monitor, ruta) = l.faltan.remove(i);
        match imagen {
            Ok(pixeles) => {
                self.gl.suelto();
                let t = Rc::new(self.gl.textura(&pixeles, medida.0, medida.1));
                l.listas.push((monitor, ruta, Fuente::Imagen(t)));
            }
            Err(e) => eprintln!("papples: {e}"),
        }
        self.estrenar();
    }

    /// Pone los lotes que ya están completos, todos sus monitores a la vez.
    fn estrenar(&mut self) {
        while let Some(i) = self.lotes.iter().position(|l| l.faltan.is_empty()) {
            let lote = self.lotes.remove(i);
            for (monitor, ruta, fuente) in lote.listas {
                if let Some(c) = self.capas.iter_mut().find(|c| c.nombre == monitor) {
                    c.ruta = Some(ruta);
                    c.despues = None;
                    c.mostrar(fuente, lote.cambio);
                }
            }
        }
        self.redibujar();
    }

    // ---- vídeo

    fn atender_videos(&mut self) {
        self.gl.suelto();
        let vivas: Vec<Rc<Pelicula>> = self.peliculas.iter().filter_map(Weak::upgrade).collect();
        let mut listos = false;
        for p in vivas {
            let cambio = p.video.borrow_mut().tomar();
            let fallo = p.video.borrow().fallo();
            if cambio || fallo.is_some() {
                listos |= self.lista(&p, fallo);
            }
            if cambio {
                for i in 0..self.capas.len() {
                    let c = &self.capas[i];
                    if [&c.actual, &c.previa].into_iter().flatten().any(|f| f.es(&p)) {
                        self.dibujar(i);
                    }
                }
            }
        }
        if listos {
            self.estrenar();
        }
    }

    /// Un vídeo ya tiene algo que enseñar, o no lo tendrá. Devuelve si algún lote lo esperaba.
    fn lista(&mut self, p: &Rc<Pelicula>, fallo: Option<String>) -> bool {
        let mut esperado = false;
        for l in &mut self.lotes {
            let suyos: Vec<String> = l.listas.iter().filter(|(_, _, f)| f.es(p)).map(|(m, _, _)| m.clone()).collect();
            let antes = l.faltan.len();
            l.faltan.retain(|(m, _)| !suyos.contains(m));
            esperado |= l.faltan.len() != antes;
            if let Some(e) = &fallo
                && !suyos.is_empty()
            {
                // Se queda el fondo que había.
                eprintln!("papples: {}: {e}", p.ruta.display());
                l.listas.retain(|(m, _, _)| !suyos.contains(m));
            }
        }
        esperado
    }

    /// Un vídeo que nadie ve (pantalla bloqueada, juego en pantalla completa, monitor apagado) no se decodifica.
    fn revisar_pausas(&mut self) {
        for p in self.peliculas.iter().filter_map(Weak::upgrade) {
            let suya = |c: &&Capa| [&c.actual, &c.previa].into_iter().flatten().chain(c.despues.as_ref().map(|d| &d.0)).any(|f| f.es(&p));
            let en_lote = self.lotes.iter().any(|l| l.listas.iter().any(|(_, _, f)| f.es(&p)));
            let visible = en_lote || self.capas.iter().filter(suya).any(|c| !self.tapados.contains(&c.nombre) && c.esperando.is_none_or(|t| t.elapsed() < TAPADO));
            p.video.borrow().pausar(self.pausa || self.bloqueada || !visible);
        }
    }

    // ---- dibujo

    fn redibujar(&mut self) {
        for i in 0..self.capas.len() {
            self.dibujar(i);
        }
    }

    fn dibujar(&mut self, i: usize) {
        let c = &mut self.capas[i];
        if c.esperando.is_some() {
            c.sucia = true;
            return;
        }
        let (Some(lienzo), Some(nuevo)) = (&c.lienzo, c.actual.as_ref().and_then(Fuente::textura)) else { return };
        c.sucia = false;
        let (mut paso, mut avance) = (Paso::Fundido, 1.0);
        if let Some((cambio, inicio)) = c.cambio {
            let t = inicio.elapsed().as_secs_f32() / cambio.dura.max(0.01);
            if t < 1.0 {
                (paso, avance) = (cambio.paso, curva(t));
                c.sucia = true;
            } else {
                c.cambio = None;
                c.previa = None;
                if let Some((fuente, cambio)) = c.despues.take() {
                    c.mostrar(fuente, Some(cambio));
                    return self.dibujar(i);
                }
            }
        }
        let previo = c.previa.as_ref().and_then(Fuente::textura).unwrap_or(self.negro.id);
        let s = c.capa.wl_surface();
        s.frame(&self.qh, FrameCallbackData(s.clone()));
        match self.gl.dibujar(lienzo, previo, nuevo, paso, avance) {
            Ok(()) => c.esperando = Some(Instant::now()),
            Err(e) => eprintln!("papples: {e}"),
        }
    }

    fn indice(&self, s: &wl_surface::WlSurface) -> Option<usize> {
        self.capas.iter().position(|c| c.capa.wl_surface() == s)
    }
}

impl Capa {
    fn mostrar(&mut self, fuente: Fuente, cambio: Option<Cambio>) {
        let previa = self.actual.replace(fuente);
        // El primer fondo de un monitor aparece desde negro con un fundido corto, sin transición.
        let cambio = if previa.is_some() { cambio } else { Some(Cambio { paso: Paso::Fundido, dura: 0.3 }) };
        self.cambio = cambio.map(|c| (c, Instant::now()));
        self.previa = previa.filter(|_| cambio.is_some());
    }
}

/// cubic-bezier(.22, 1, .36, 1): sale rápido y frena, como el resto del escritorio.
fn curva(x: f32) -> f32 {
    let b = |t: f32, a: f32, c: f32| 3.0 * (1.0 - t).powi(2) * t * a + 3.0 * (1.0 - t) * t * t * c + t * t * t;
    let (mut menor, mut mayor) = (0.0f32, 1.0f32);
    for _ in 0..20 {
        let medio = (menor + mayor) / 2.0;
        if b(medio, 0.22, 0.36) < x { menor = medio } else { mayor = medio }
    }
    b((menor + mayor) / 2.0, 1.0, 1.0)
}

/// Los píxeles de verdad del monitor, también con escala fraccionaria o girado.
fn medida_real(info: Option<OutputInfo>, logica: (u32, u32)) -> (u32, u32) {
    let Some(info) = info else { return logica };
    use wl_output::Transform as T;
    let girado = matches!(info.transform, T::_90 | T::_270 | T::Flipped90 | T::Flipped270);
    if let Some((a, b)) = info.modes.iter().find(|m| m.current).map(|m| m.dimensions) {
        let (a, b) = if girado { (b, a) } else { (a, b) };
        let (ex, ey) = (a as f32 / logica.0 as f32, b as f32 / logica.1 as f32);
        if a > 0 && b > 0 && (ex - ey).abs() < 0.02 {
            return (a as u32, b as u32);
        }
    }
    let e = info.scale_factor.max(1) as u32;
    (logica.0 * e, logica.1 * e)
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, capa: &LayerSurface) {
        if let Some(i) = self.indice(capa.wl_surface()) {
            self.quitar(i);
        }
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, capa: &LayerSurface, c: LayerSurfaceConfigure, _: u32) {
        let Some(i) = self.indice(capa.wl_surface()) else { return };
        let info = self.salidas.info(&self.capas[i].salida);
        let logica = (c.new_size.0.max(1), c.new_size.1.max(1));
        let capa = &mut self.capas[i];
        let medida = if capa.vista.is_some() { medida_real(info, logica) } else { logica };
        if let Some(v) = &capa.vista {
            v.set_destination(logica.0 as i32, logica.1 as i32);
        }
        if capa.medida == medida {
            capa.esperando = None;
            return self.dibujar(i);
        }
        capa.medida = medida;
        match &mut capa.lienzo {
            Some(l) => l.medir(medida.0, medida.1),
            None => match self.gl.lienzo(capa.capa.wl_surface(), medida.0, medida.1) {
                Ok(l) => capa.lienzo = Some(l),
                Err(e) => return eprintln!("papples: {e}"),
            },
        }
        capa.esperando = None;
        self.dibujar(i); // estirado, mientras llega el de la medida nueva
        let nombre = self.capas[i].nombre.clone();
        if let Some(ruta) = self.pedidos.get(&nombre).cloned() {
            self.poner(vec![(nombre, ruta)], None);
        }
    }
}

impl App {
    fn quitar(&mut self, i: usize) {
        let mut c = self.capas.remove(i);
        if let Some(l) = c.lienzo.take() {
            self.gl.soltar(l);
        }
        if let Some(v) = &c.vista {
            v.destroy();
        }
        self.gl.suelto();
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, s: &wl_surface::WlSurface, _: u32) {
        let Some(i) = self.indice(s) else { return };
        let espera = self.capas[i].esperando.take();
        if espera.is_some_and(|t| t.elapsed() >= TAPADO) {
            self.revisar_pausas(); // se vuelve a ver: el vídeo sigue enseguida
        }
        if self.capas[i].sucia {
            self.dibujar(i);
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.salidas
    }

    fn new_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, salida: wl_output::WlOutput) {
        if self.capas.iter().any(|c| c.salida == salida) {
            return;
        }
        let superficie = self.compositor.create_surface(qh);
        let vista = self.viewporter.get().ok().map(|v| v.get_viewport(&superficie, qh, ()));
        // Sin zona de entrada: los clics siguen de largo.
        if let Ok(nada) = Region::new(&self.compositor) {
            superficie.set_input_region(Some(nada.wl_region()));
        }
        let capa = self.shell.create_layer_surface(qh, superficie, Layer::Background, Some("papples"), Some(&salida));
        capa.set_anchor(Anchor::all());
        capa.set_exclusive_zone(-1);
        capa.set_keyboard_interactivity(KeyboardInteractivity::None);
        capa.commit();
        self.capas.push(Capa {
            nombre: self.salidas.info(&salida).and_then(|i| i.name).unwrap_or_default(),
            salida,
            capa,
            vista,
            medida: (0, 0),
            lienzo: None,
            ruta: None,
            actual: None,
            previa: None,
            cambio: None,
            despues: None,
            esperando: None,
            sucia: false,
        });
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, salida: wl_output::WlOutput) {
        if let Some(i) = self.capas.iter().position(|c| c.salida == salida) {
            self.quitar(i);
        }
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registro
    }
    registry_handlers![OutputState];
}

impl AsMut<SimpleGlobal<wp_viewporter::WpViewporter, 1>> for App {
    fn as_mut(&mut self) -> &mut SimpleGlobal<wp_viewporter::WpViewporter, 1> {
        &mut self.viewporter
    }
}

wayland_client::delegate_noop!(App: ignore wp_viewport::WpViewport);
wayland_client::delegate_noop!(App: ignore wp_viewporter::WpViewporter);
smithay_client_toolkit::delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);

#[cfg(test)]
mod pruebas {
    #[test]
    fn la_curva_va_de_0_a_1_sin_retroceder() {
        assert!(super::curva(0.0) < 0.001 && super::curva(1.0) > 0.999);
        let puntos: Vec<f32> = (0..=50).map(|i| super::curva(i as f32 / 50.0)).collect();
        assert!(puntos.windows(2).all(|p| p[1] >= p[0]));
    }
}
