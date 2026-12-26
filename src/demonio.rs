//! El proceso que dibuja los fondos: una superficie por monitor, debajo de todo.
//!
//! Un fondo nuevo se prepara mientras se sigue viendo el anterior, y los de una misma orden empiezan
//! a la vez. Si llega otro a media transición, la que había sigue debajo hasta acabar. De un vídeo se muestra enseguida su primer cuadro guardado, y mpv sigue desde ahí.

use crate::ajustes::Ajustes;
use crate::gl::{self, Cuadro, Gl, Lienzo, Nivel, Paso, Textura};
use crate::hypr;
use crate::idioma::t;
use crate::imagen;
use crate::orden::{self, Orden, Pedido, TODOS};
use crate::pase::Pase;
use calloop::channel::{self, Sender};
use calloop::generic::Generic;
use calloop::ping::{self, Ping};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction};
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
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use papples::video::{Encargo, Video};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_surface};
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};

/// Con un cuadro listo y sin que el monitor lo pida durante este tiempo, nadie está viendo el fondo.
const TAPADO: Duration = Duration::from_millis(700);
const REVISION: Duration = Duration::from_millis(500);
/// Lo más que se hace esperar a quien pone un fondo; `papples` se cansa a los 5 segundos.
const PACIENCIA: Duration = Duration::from_secs(3);
/// Cada cuánto se mira si el cursor se movió, cuando está quieto y cuando no. Lo primero solo sirve para darse cuenta:
/// mientras el fondo se mueve se mira además en cada cuadro, justo antes de dibujarlo.
const CURSOR_QUIETO: Duration = Duration::from_millis(50);
const CURSOR_MOVIDO: Duration = Duration::from_millis(8);
/// Lo que se espera a que un ajuste deje de cambiar antes de volver a preparar los fondos con el margen nuevo.
const ASENTADO: Duration = Duration::from_millis(150);
/// Sin moverse este tiempo, el cursor está parado.
const PARADO: Duration = Duration::from_millis(150);
/// Cuántas transiciones pueden ir a la vez en un monitor: cada una guarda su fondo en la tarjeta gráfica.
const A_LA_VEZ: usize = 10;

/// Un vídeo abierto; los monitores con el mismo archivo y la misma medida lo comparten.
struct Pelicula {
    pedido: Pedido,
    medida: (u32, u32),
    video: RefCell<Video>,
    primero: RefCell<Option<Textura>>,
}

/// Una imagen abierta, o abriéndose; se comparte igual que los vídeos.
struct Foto {
    pedido: Pedido,
    medida: (u32, u32),
    version: Version,
    textura: RefCell<Option<Textura>>,
    /// Mientras exista, alguien la quiere.
    _vale: Arc<()>,
}

/// Fecha y tamaño del archivo: con el mismo nombre puede haber después otra imagen.
type Version = Option<(SystemTime, u64)>;

fn version(ruta: &Path) -> Version {
    let datos = std::fs::metadata(ruta).ok()?;
    Some((datos.modified().ok()?, datos.len()))
}

#[derive(Clone)]
enum Fuente {
    Imagen(Rc<Foto>),
    Video(Rc<Pelicula>),
}

impl Fuente {
    fn textura(&self) -> Option<glow::Texture> {
        match self {
            Self::Imagen(f) => f.textura.borrow().as_ref().map(|t| t.id),
            Self::Video(p) => p.video.borrow().textura().or(p.primero.borrow().as_ref().map(|t| t.id)),
        }
    }

    fn medida(&self) -> (u32, u32) {
        match self {
            Self::Imagen(f) => f.medida,
            Self::Video(p) => p.medida,
        }
    }

    fn es(&self, otra: &Self) -> bool {
        match (self, otra) {
            (Self::Imagen(a), Self::Imagen(b)) => Rc::ptr_eq(a, b),
            (Self::Video(a), Self::Video(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    fn ruta(&self) -> &Path {
        match self {
            Self::Imagen(f) => &f.pedido.ruta,
            Self::Video(p) => &p.pedido.ruta,
        }
    }
}

#[derive(Clone, Copy)]
struct Cambio {
    paso: Paso,
    dura: f32,
}

/// Un número que va hasta otro sin saltos, aunque el destino cambie a medio camino.
#[derive(Clone, Copy)]
struct Suave {
    desde: f32,
    hasta: f32,
    inicio: Instant,
    dura: f32,
}

impl Suave {
    fn en(x: f32, dura: f32) -> Self {
        Self { desde: x, hasta: x, inicio: Instant::now(), dura }
    }

    fn valor(&self) -> f32 {
        let x = self.inicio.elapsed().as_secs_f32() / self.dura;
        if x >= 1.0 { self.hasta } else { self.desde + (self.hasta - self.desde) * curva(x) }
    }

    /// Devuelve si hay algo que mover.
    fn ir(&mut self, x: f32) -> bool {
        if x == self.hasta {
            return false;
        }
        (self.desde, self.hasta, self.inicio) = (self.valor(), x, Instant::now());
        true
    }

    fn quieto(&self) -> bool {
        self.desde == self.hasta || self.inicio.elapsed().as_secs_f32() >= self.dura
    }
}

/// Un número atado a su destino con un muelle que no rebota: arranca y frena poco a poco y, si el destino cambia
/// a medio camino, sigue con la velocidad que llevaba.
#[derive(Clone, Copy)]
struct Muelle {
    hasta: f32,
    /// Lo que falta es `(aparte + empuje * t) * exp(-fuerza * t)`.
    aparte: f32,
    empuje: f32,
    fuerza: f32,
    inicio: Instant,
}

impl Muelle {
    fn en(x: f32) -> Self {
        Self { hasta: x, aparte: 0.0, empuje: 0.0, fuerza: 1.0, inicio: Instant::now() }
    }

    /// Dónde está y a qué velocidad va, pasados `t` segundos.
    fn a_los(&self, t: f32) -> (f32, f32) {
        let (queda, baja) = (self.aparte + self.empuje * t, (-self.fuerza * t).exp());
        (self.hasta + queda * baja, (self.empuje - self.fuerza * queda) * baja)
    }

    fn valor(&self) -> f32 {
        if self.quieto() { self.hasta } else { self.a_los(self.inicio.elapsed().as_secs_f32()).0 }
    }

    /// Devuelve si hay algo que mover. A los `dura` segundos solo falta el 1 %.
    fn ir(&mut self, x: f32, dura: f32) -> bool {
        if x == self.hasta {
            return false;
        }
        let (donde, velocidad) = if self.quieto() { (self.hasta, 0.0) } else { self.a_los(self.inicio.elapsed().as_secs_f32()) };
        self.salir(donde, velocidad, x, dura);
        true
    }

    fn salir(&mut self, donde: f32, velocidad: f32, x: f32, dura: f32) {
        let fuerza = 6.64 / dura;
        let aparte = donde - x;
        *self = Self { hasta: x, aparte, empuje: velocidad + fuerza * aparte, fuerza, inicio: Instant::now() };
    }

    fn quieto(&self) -> bool {
        self.aparte == 0.0 && self.empuje == 0.0 || self.inicio.elapsed().as_secs_f32() * self.fuerza >= 10.0
    }
}

/// Por dónde fue pasando el cursor, para seguirlo con retraso.
#[derive(Default)]
struct Rastro {
    /// Una parada son dos puntos iguales: cuando llegó y la última vez que se vio ahí.
    puntos: VecDeque<(Instant, (f32, f32))>,
    /// Cuándo se movió por última vez.
    movido: Option<Instant>,
}

impl Rastro {
    fn apuntar(&mut self, ahora: Instant, donde: (f32, f32)) {
        let n = self.puntos.len();
        if n >= 2 && self.puntos[n - 1].1 == donde && self.puntos[n - 2].1 == donde {
            self.puntos[n - 1].0 = ahora;
            return;
        }
        if self.puntos.back().is_some_and(|p| p.1 != donde) {
            self.movido = Some(ahora);
        }
        self.puntos.push_back((ahora, donde));
    }

    /// Dónde estaba en ese momento, que no puede ser anterior al de la última pregunta. Entre dos puntos, en línea recta.
    fn en(&mut self, cuando: Instant) -> Option<(f32, f32)> {
        while self.puntos.len() > 2 && self.puntos[1].0 <= cuando {
            self.puntos.pop_front();
        }
        let &(t0, a) = self.puntos.front()?;
        let Some(&(t1, b)) = self.puntos.get(1) else { return Some(a) };
        let total = t1.saturating_duration_since(t0).as_secs_f32();
        let va = if total > 0.0 { (cuando.saturating_duration_since(t0).as_secs_f32() / total).min(1.0) } else { 1.0 };
        Some((a.0 + (b.0 - a.0) * va, a.1 + (b.1 - a.1) * va))
    }

    fn quieto(&self, ahora: Instant, espera: Duration) -> bool {
        self.movido.is_none_or(|t| ahora.saturating_duration_since(t) > espera + PARADO)
    }
}

/// Un fondo que está apareciendo sobre los anteriores.
struct Entrada<F> {
    fondo: F,
    cambio: Cambio,
    inicio: Instant,
    origen: (f32, f32),
}

impl<F> Entrada<F> {
    /// De 0 a 1, en tiempo.
    fn va(&self) -> f32 {
        self.inicio.elapsed().as_secs_f32() / self.cambio.dura.max(0.01)
    }
}

/// El fondo que se ve entero y, encima, los que están entrando, cada uno a su ritmo.
struct Pila<F> {
    base: Option<F>,
    entran: Vec<Entrada<F>>,
}

impl<F> Pila<F> {
    /// El último que se pidió.
    fn actual(&self) -> Option<&F> {
        self.entran.last().map(|e| &e.fondo).or(self.base.as_ref())
    }

    fn todos(&self) -> impl Iterator<Item = &F> {
        self.base.iter().chain(self.entran.iter().map(|e| &e.fondo))
    }

    fn poner(&mut self, fondo: F, cambio: Option<Cambio>, origen: (f32, f32)) {
        // El primer fondo de un monitor aparece desde negro con un fundido corto, sin transición.
        let cambio = if self.actual().is_some() { cambio } else { Some(Cambio { paso: Paso::Fundido, dura: 0.3 }) };
        match cambio {
            Some(cambio) => self.entran.push(Entrada { fondo, cambio, inicio: Instant::now(), origen }),
            None => (self.base, self.entran) = (Some(fondo), Vec::new()),
        }
        if self.entran.len() > A_LA_VEZ {
            self.asentar(0);
        }
    }

    /// Esa entrada pasa a verse entera, y lo que tapa sobra.
    fn asentar(&mut self, i: usize) {
        self.base = self.entran.drain(..=i).next_back().map(|e| e.fondo);
    }

    fn acabar_las_hechas(&mut self) {
        if let Some(i) = self.entran.iter().rposition(|e| e.va() >= 1.0) {
            self.asentar(i);
        }
    }
}

struct Capa {
    salida: wl_output::WlOutput,
    nombre: String,
    capa: LayerSurface,
    vista: Option<wp_viewport::WpViewport>,
    logica: (u32, u32),
    medida: (u32, u32),
    lienzo: Option<Lienzo>,
    ruta: Option<PathBuf>,
    /// Por qué no se pudo poner lo último que se pidió.
    fallo: Option<String>,
    fondos: Pila<Fuente>,
    /// El sitio del escritorio que se ve, de 0 a 1, y cuánto se notan el desenfoque y la sombra.
    sitio: Muelle,
    /// Dónde está el cursor en este monitor, a lo ancho y a lo alto, de 0 a 1.
    raton: [Muelle; 2],
    con_raton: bool,
    efecto: Suave,
    /// Lo que se pone cuando acabe lo que haya, y de dónde sale.
    despues: Option<(Fuente, Cambio, (f32, f32))>,
    esperando: Option<Instant>,
    sucia: bool,
}

/// Quien pidió unos fondos, que espera a saber si se pudieron abrir. Se le contesta al soltarlo: cuando ya no
/// queda ningún lote suyo, o al cabo de `PACIENCIA`.
struct Espera {
    conexion: RefCell<Option<UnixStream>>,
    desde: Instant,
    fallos: RefCell<Vec<String>>,
}

impl Espera {
    fn fallo(&self, que: String) {
        let mut fallos = self.fallos.borrow_mut();
        if !fallos.contains(&que) {
            fallos.push(que);
        }
    }

    fn contestar(&self) {
        if let Some(c) = self.conexion.borrow_mut().take() {
            responder(c, &serde_json::json!({ "ok": true, "failed": *self.fallos.borrow() }));
        }
    }
}

impl Drop for Espera {
    fn drop(&mut self) {
        self.contestar();
    }
}

fn responder(mut conexion: UnixStream, que: &serde_json::Value) {
    let _ = conexion.write_all(que.to_string().as_bytes());
}

/// Los fondos de una orden, hasta que estén todos.
struct Lote {
    espera: Option<Rc<Espera>>,
    cambio: Option<Cambio>,
    faltan: Vec<(String, PathBuf)>,
    listas: Vec<(String, PathBuf, Fuente)>,
}

impl Lote {
    fn olvidar(&mut self, monitores: &[String]) {
        self.faltan.retain(|(m, _)| !monitores.contains(m));
        self.listas.retain(|(m, _, _)| !monitores.contains(m));
    }
}

enum Llegada {
    Imagen { pedido: Pedido, medida: (u32, u32), version: Version, imagen: Result<RgbaImage, String> },
    /// El primer cuadro de un vídeo que ya se vio antes.
    Cuadro { pedido: Pedido, medida: (u32, u32), imagen: RgbaImage },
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
    fotos: Vec<Weak<Foto>>,
    lotes: Vec<Lote>,
    esperas: Vec<Weak<Espera>>,
    /// Quien puso los primeros fondos, antes de que hubiera monitores: se preparan al aparecer estos.
    estreno: Option<Rc<Espera>>,
    /// Lo que se pidió para cada monitor, también para los que ahora no están.
    pedidos: BTreeMap<String, Pedido>,
    pases: BTreeMap<String, Pase>,
    ajustes: Ajustes,
    negro: Rc<Foto>,
    pausa: bool,
    bloqueada: bool,
    tapados: Vec<String>,
    /// Si lo que se sabe de Hyprland está al día. Cuando nada depende de ello, no se le pregunta.
    al_dia: bool,
    /// Cuándo hay que volver a preparar los fondos, porque cambió cuánto les tiene que sobrar.
    rehacer: Option<Instant>,
    rastro: Rastro,
    /// Si ya hay un reloj mirando el cursor.
    vigilado: bool,
    bucle: LoopHandle<'static, App>,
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
        eprintln!("papples: {}", t("no hay una sesión de Wayland", "there is no Wayland session"));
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
    let negro = Rc::new(Foto {
        pedido: Pedido { ruta: PathBuf::new(), foco: (0.5, 0.5) },
        medida: (1, 1),
        version: None,
        textura: RefCell::new(Some(gl.textura(&[0, 0, 0, 255], 1, 1))),
        _vale: Arc::default(),
    });
    let (pedidos, pases) = orden::recordados();
    let mut app = App {
        registro: RegistryState::new(&globales),
        salidas: OutputState::new(&globales, &qh),
        compositor: CompositorState::bind(&globales, &qh).map_err(|e| e.to_string())?,
        shell: LayerShell::bind(&globales, &qh).map_err(|_| t("este compositor no tiene wlr-layer-shell", "this compositor does not support wlr-layer-shell"))?,
        viewporter: SimpleGlobal::bind(&globales, &qh).map_err(|e| e.to_string())?,
        qh,
        gl,
        capas: Vec::new(),
        peliculas: Vec::new(),
        fotos: Vec::new(),
        lotes: Vec::new(),
        esperas: Vec::new(),
        estreno: None,
        pedidos,
        pases,
        ajustes: Ajustes::leer(),
        negro,
        pausa: false,
        bloqueada: false,
        tapados: Vec::new(),
        al_dia: false,
        rehacer: None,
        rastro: Rastro::default(),
        vigilado: false,
        bucle: bucle.clone(),
        llegadas,
        ping,
        fin: None,
    };
    WaylandSource::new(conexion.clone(), cola).insert(bucle.clone()).map_err(|e| e.to_string())?;
    let error = |e: &dyn std::fmt::Display| format!("{}: {e}", t("bucle de eventos", "event loop"));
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
            while let Ok((conexion, _)) = escucha.accept() {
                app.conversar(conexion);
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| error(&e))?;
    bucle
        .insert_source(Timer::from_duration(REVISION), |_, _, app: &mut App| {
            // Solo se pregunta si hay algún vídeo o se sigue al cursor.
            app.bloqueada = (app.ajustes.raton > 0 || app.peliculas.iter().any(|p| p.strong_count() > 0)) && hypr::bloqueada();
            if !app.al_dia && app.importa_hyprland() {
                app.mirar_escritorios();
            }
            app.revisar_pausas();
            app.revisar_pases();
            app.revisar_esperas();
            TimeoutAction::ToDuration(REVISION)
        })
        .map_err(|e| error(&e))?;
    if let Some(s) = hypr::sucesos() {
        bucle
            .insert_source(Generic::new(s, Interest::READ, Mode::Level), |_, s, app: &mut App| {
                match hypr::leer_sucesos(s) {
                    Some(true) => app.mirar_escritorios(),
                    Some(false) => {}
                    None => return Ok(PostAction::Remove),
                }
                Ok(PostAction::Continue)
            })
            .map_err(|e| error(&e))?;
    }
    app.vigilar_cursor();
    while app.fin.is_none() {
        if let Err(e) = eventos.dispatch(None, &mut app) {
            eprintln!("papples: {}: {e}", t("se perdió la conexión con el compositor", "lost the connection to the compositor"));
            return Ok(crate::NO_INSISTIR);
        }
        gl::atender_cola(&conexion);
    }
    Ok(app.fin.unwrap_or(0))
}

impl App {
    // ---- órdenes

    fn conversar(&mut self, conexion: UnixStream) {
        // Quien escribe es `papples`, que manda todo de una vez; el límite es por si se conecta otra cosa.
        let _ = conexion.set_nonblocking(false);
        let _ = conexion.set_read_timeout(Some(Duration::from_millis(200)));
        let _ = conexion.set_write_timeout(Some(Duration::from_millis(200)));
        let mut texto = String::new();
        if (&conexion).take(64 * 1024).read_to_string(&mut texto).is_err() {
            return;
        }
        let respuesta = match Orden::de_texto(&texto) {
            Ok(o @ (Orden::Poner { .. } | Orden::Pase { .. } | Orden::Siguiente(_))) => {
                let espera = Rc::new(Espera { conexion: RefCell::new(None), desde: Instant::now(), fallos: RefCell::default() });
                let r = self.obedecer(o, Some(&espera));
                if r["ok"] == true {
                    *espera.conexion.borrow_mut() = Some(conexion);
                    self.esperas.push(Rc::downgrade(&espera));
                    if self.capas.iter().all(|c| c.medida.0 == 0) {
                        self.estreno = Some(espera);
                    }
                    return;
                }
                r
            }
            Ok(o) => self.obedecer(o, None),
            Err(e) => serde_json::json!({ "ok": false, "error": e }),
        };
        responder(conexion, &respuesta);
    }

    fn revisar_esperas(&mut self) {
        self.esperas.retain(|e| match e.upgrade() {
            Some(e) if e.desde.elapsed() >= PACIENCIA => {
                e.contestar();
                false
            }
            e => e.is_some(),
        });
        self.estreno.take_if(|e| e.desde.elapsed() >= PACIENCIA);
    }

    fn obedecer(&mut self, orden: Orden, espera: Option<&Rc<Espera>>) -> serde_json::Value {
        match orden {
            Orden::Poner { fondos, paso, dura } => {
                let nombres: Vec<String> = fondos.iter().map(|(m, _)| m.clone()).collect();
                if nombres.iter().any(|m| m == TODOS) {
                    self.pedidos.clear();
                    self.pases.clear();
                }
                for (m, p) in fondos {
                    self.pases.remove(&m);
                    self.pedidos.insert(m, p);
                }
                self.estrenar_pedidos(&nombres, paso.map(|paso| Cambio { paso, dura }), espera);
            }
            Orden::Pase { monitor, mut pase, queda } => {
                if crate::pase::listar(&pase.carpeta).is_empty() {
                    let que = t("no hay imágenes ni vídeos en", "there are no images or videos in");
                    return serde_json::json!({ "ok": false, "error": format!("{que} {}", pase.carpeta.display()) });
                }
                if queda {
                    // También los de monitores que todavía no aparecieron: al entrar, esto llega antes que ellos.
                    let suyo = |m: &String| m != TODOS && (monitor == TODOS || *m == monitor);
                    let mut puestos: BTreeMap<String, PathBuf> = self.pedidos.iter().map(|(m, p)| (m.clone(), p.ruta.clone())).collect();
                    for m in self.capas.iter().map(|c| c.nombre.clone()).collect::<Vec<_>>() {
                        puestos.extend(self.le_toca(&m).map(|p| (m, p.ruta)));
                    }
                    pase.puestos = puestos.into_iter().filter(|(m, _)| suyo(m)).collect();
                }
                if monitor == TODOS {
                    self.pedidos.clear();
                    self.pases.clear();
                }
                let cambio = Paso::de_nombre(&pase.paso).map(|paso| Cambio { paso, dura: pase.dura });
                self.pedidos.remove(&monitor);
                self.pases.insert(monitor.clone(), pase);
                if queda {
                    // Lo que se estuviera poniendo termina de ponerse.
                    orden::recordar(&self.pedidos, &self.pases);
                } else {
                    self.estrenar_pedidos(&[monitor], cambio, espera);
                }
            }
            Orden::PararPase(monitor) => {
                let cuales: Vec<String> = self.pases.keys().filter(|m| monitor.as_ref().is_none_or(|n| n == *m)).cloned().collect();
                for p in cuales.iter().filter_map(|m| self.pases.remove(m)) {
                    // Se queda el que se ve.
                    for (m, ruta) in p.puestos {
                        self.pedidos.entry(m).or_insert(Pedido { ruta, foco: (0.5, 0.5) });
                    }
                }
                orden::recordar(&self.pedidos, &self.pases);
            }
            Orden::Siguiente(monitor) => {
                let cuales: Vec<String> = match &monitor {
                    // El suyo, o el de todos.
                    Some(m) => [m.as_str(), TODOS].iter().find(|m| self.pases.contains_key(**m)).map(|m| m.to_string()).into_iter().collect(),
                    None => self.pases.keys().cloned().collect(),
                };
                if cuales.is_empty() {
                    return serde_json::json!({ "ok": false, "error": t("no hay ningún pase de fondos", "there is no slideshow") });
                }
                for m in cuales {
                    self.avanzar(&m, monitor.as_deref().filter(|x| *x != TODOS), espera);
                }
            }
            Orden::Ajustes => {
                let antes = std::mem::replace(&mut self.ajustes, Ajustes::leer());
                self.mirar_escritorios();
                self.vigilar_cursor();
                let margen = |a: &Ajustes| (a.deslizar, a.en_vertical, a.raton);
                if margen(&antes) != margen(&self.ajustes) {
                    self.rehacer = Some(Instant::now() + ASENTADO);
                    // Con un deslizador llegan muchos seguidos: solo cuenta el último.
                    let _ = self.bucle.insert_source(Timer::from_duration(ASENTADO), |_, _, app: &mut App| {
                        if app.rehacer.take_if(|t| *t <= Instant::now()).is_some() {
                            app.estrenar_pedidos(&[TODOS.into()], None, None);
                        }
                        TimeoutAction::Drop
                    });
                }
                self.redibujar();
            }
            Orden::Probar { monitor, paso, dura } => {
                let cursor = self.cursor();
                for c in self.capas.iter_mut().filter(|c| monitor.as_ref().is_none_or(|m| *m == c.nombre)) {
                    // Si ya se estaba probando, lo que toca enseñar es lo que venía después del negro.
                    let fondo = c.despues.take().map(|d| d.0).or(c.fondos.actual().cloned());
                    if let Some(fondo) = fondo {
                        c.fondos.poner(Fuente::Imagen(self.negro.clone()), Some(Cambio { paso: Paso::Fundido, dura: 0.35 }), (0.5, 0.5));
                        // Sin transición, un cambio que no dura nada.
                        let cambio = paso.map_or(Cambio { paso: Paso::Fundido, dura: 0.0 }, |paso| Cambio { paso, dura });
                        c.despues = Some((fondo, cambio, origen(&self.salidas, &c.salida, cursor)));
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
                let mut v = serde_json::json!({ "path": c.ruta, "size": [c.medida.0, c.medida.1], "changing": !c.fondos.entran.is_empty(), "error": c.fallo });
                if let Some(Fuente::Video(p)) = c.fondos.actual() {
                    let video = p.video.borrow();
                    let d = video.datos();
                    v["video"] = serde_json::json!({
                        "second": d.segundo,
                        "paused": d.pausado,
                        "decoder": d.decodifica,
                        "dropped": d.perdidos,
                        "error": video.fallo(),
                    });
                }
                (c.nombre.clone(), v)
            })
            .collect();
        let pases: serde_json::Map<_, _> = (self.pases.iter())
            .map(|(m, p)| {
                let falta = p.proximo.saturating_duration_since(Instant::now()).as_secs();
                (m.clone(), serde_json::json!({ "folder": p.carpeta, "every": p.cada.as_secs(), "random": p.azar, "next": falta }))
            })
            .collect();
        serde_json::json!({ "ok": true, "monitors": capas, "slideshows": pases, "paused": self.pausa })
    }

    // ---- preparar fondos

    /// Lo que tiene que verse en un monitor: lo suyo, lo de todos o, antes que nada, lo de cualquier otro.
    fn le_toca(&mut self, monitor: &str) -> Option<Pedido> {
        let del_pase = |p: &mut Pase| {
            let ruta = p.puestos.get(monitor).filter(|r| r.is_file()).cloned().or_else(|| p.siguiente(monitor))?;
            Some(Pedido { ruta, foco: (0.5, 0.5) })
        };
        for m in [monitor, TODOS] {
            if let Some(p) = self.pases.get_mut(m) {
                return del_pase(p);
            }
            if let Some(p) = self.pedidos.get(m) {
                return Some(p.clone());
            }
        }
        self.pedidos.values().next().cloned().or_else(|| self.pases.values_mut().next().and_then(del_pase))
    }

    /// Recuerda lo pedido y lo pone donde cambie: en los monitores nombrados y en los que aún no tengan nada.
    fn estrenar_pedidos(&mut self, nombres: &[String], cambio: Option<Cambio>, espera: Option<&Rc<Espera>>) {
        orden::recordar(&self.pedidos, &self.pases);
        let todos = nombres.iter().any(|m| m == TODOS);
        let cuales: Vec<String> = (self.capas.iter())
            .filter(|c| c.medida.0 > 0 && (todos || nombres.contains(&c.nombre) || c.ruta.is_none()))
            .map(|c| c.nombre.clone())
            .collect();
        let fondos = cuales.into_iter().filter_map(|m| self.le_toca(&m).map(|p| (m, p))).collect();
        self.poner(fondos, cambio, espera);
    }

    /// Pasa al siguiente en los monitores de ese pase, o en uno solo.
    fn avanzar(&mut self, cual: &str, solo: Option<&str>, espera: Option<&Rc<Espera>>) {
        let suyos: Vec<String> = (self.capas.iter())
            .map(|c| &c.nombre)
            .filter(|n| if cual == TODOS { !self.pases.contains_key(*n) && !self.pedidos.contains_key(*n) } else { *n == cual })
            .filter(|n| solo.is_none_or(|m| m == *n))
            // A pantalla completa nadie lo vería, y preparar una imagen le quitaría fuerza a un juego.
            .filter(|n| solo.is_some() || !self.tapados.contains(n))
            .cloned()
            .collect();
        let Some(p) = self.pases.get_mut(cual) else { return };
        p.proximo = Instant::now() + p.cada;
        let cambio = Paso::de_nombre(&p.paso).map(|paso| Cambio { paso, dura: p.dura });
        let fondos = suyos.into_iter().filter_map(|m| p.siguiente(&m).map(|ruta| (m, Pedido { ruta, foco: (0.5, 0.5) }))).collect();
        self.poner(fondos, cambio, espera);
    }

    fn revisar_pases(&mut self) {
        let ahora = Instant::now();
        for m in self.pases.iter().filter(|(_, p)| p.proximo <= ahora).map(|(m, _)| m.clone()).collect::<Vec<_>>() {
            self.avanzar(&m, None, None);
        }
    }

    fn poner(&mut self, fondos: Vec<(String, Pedido)>, cambio: Option<Cambio>, espera: Option<&Rc<Espera>>) {
        if cambio.is_none() {
            // Lo que estuviera a medias para estos monitores ya no hace falta. Con transición, se ve pasar.
            let suyos: Vec<String> = fondos.iter().map(|(m, _)| m.clone()).collect();
            self.lotes.iter_mut().for_each(|l| l.olvidar(&suyos));
        }
        let mut lote = Lote { espera: espera.cloned(), cambio, faltan: Vec::new(), listas: Vec::new() };
        for (monitor, pedido) in fondos {
            // Un monitor que no está o aún no tiene medida toma su fondo al aparecer, con `le_toca`.
            let Some(c) = self.capas.iter().find(|c| c.nombre == monitor && c.medida.0 > 0) else { continue };
            // Para deslizarse hace falta que sobre fondo a los lados.
            let medida = Margen::de(&self.ajustes, c.medida).con(c.medida);
            let ruta = pedido.ruta.clone();
            let fuente = if imagen::es_video(&ruta) { self.pelicula(&pedido, medida).map(Fuente::Video) } else { Ok(Fuente::Imagen(self.foto(&pedido, medida))) };
            match fuente {
                Ok(fuente) => {
                    if fuente.textura().is_none() {
                        lote.faltan.push((monitor.clone(), ruta.clone()));
                    }
                    lote.listas.push((monitor, ruta, fuente));
                }
                Err(e) => no_se_pudo(&mut self.capas, &[monitor], &lote.espera, &ruta, &e),
            }
        }
        self.lotes.push(lote);
        self.estrenar();
    }

    fn foto(&mut self, pedido: &Pedido, medida: (u32, u32)) -> Rc<Foto> {
        let version = version(&pedido.ruta);
        self.fotos.retain(|f| f.strong_count() > 0);
        if let Some(f) = self.la_foto(pedido, medida, version) {
            return f;
        }
        let vale = Arc::new(());
        let (enviar, suyo, la_quieren) = (self.llegadas.clone(), pedido.clone(), Arc::downgrade(&vale));
        std::thread::spawn(move || {
            let hace_falta = || la_quieren.strong_count() > 0;
            if let Some(imagen) = imagen::abrir_por_turno(&suyo.ruta, medida.0, medida.1, suyo.foco, hace_falta) {
                let _ = enviar.send(Llegada::Imagen { pedido: suyo, medida, version, imagen });
            }
        });
        let f = Rc::new(Foto { pedido: pedido.clone(), medida, version, textura: RefCell::new(None), _vale: vale });
        self.fotos.push(Rc::downgrade(&f));
        f
    }

    fn la_foto(&self, pedido: &Pedido, medida: (u32, u32), version: Version) -> Option<Rc<Foto>> {
        self.fotos.iter().filter_map(Weak::upgrade).find(|f| f.pedido == *pedido && f.medida == medida && f.version == version)
    }

    fn pelicula(&mut self, pedido: &Pedido, medida: (u32, u32)) -> Result<Rc<Pelicula>, String> {
        let ruta = pedido.ruta.as_path();
        self.peliculas.retain(|p| p.strong_count() > 0);
        if let Some(p) = self.peliculas.iter().filter_map(Weak::upgrade).find(|p| p.pedido == *pedido && p.medida == medida) {
            return Ok(p);
        }
        if !ruta.is_file() {
            return Err(t("no existe", "no such file").into());
        }
        // El primer cuadro guardado llega en unos 25 ms; mpv, en unos 250.
        let guardado = imagen::archivo(ruta, medida.0, medida.1, pedido.foco).filter(|a| a.is_file());
        if let Some(archivo) = guardado.clone() {
            let (enviar, pedido) = (self.llegadas.clone(), pedido.clone());
            std::thread::spawn(move || {
                if let Some(imagen) = imagen::primer_cuadro(&archivo, medida.0, medida.1) {
                    let _ = enviar.send(Llegada::Cuadro { pedido, medida, imagen });
                }
            });
        }
        let ping = self.ping.clone();
        let (suya, foco) = (ruta.to_owned(), pedido.foco);
        let encargo = Encargo {
            ruta: ruta.to_owned(),
            ancho: medida.0,
            alto: medida.1,
            foco,
            desde: 0.0,
            buscar: gl::buscar,
            activar: Box::new(self.gl.compartido()?),
            avisar: Box::new(move || ping.ping()),
            primero: guardado.is_none().then(|| -> Box<dyn FnOnce(Vec<u8>) + Send> {
                Box::new(move |pixeles| {
                    std::thread::spawn(move || imagen::guardar_cuadro(&suya, medida, foco, pixeles));
                })
            }),
        };
        let video = RefCell::new(Video::nuevo(self.gl.gl.clone(), encargo));
        let p = Rc::new(Pelicula { pedido: pedido.clone(), medida, video, primero: RefCell::new(None) });
        self.peliculas.push(Rc::downgrade(&p));
        Ok(p)
    }

    fn llega(&mut self, l: Llegada) {
        let listos = match l {
            Llegada::Imagen { pedido, medida, version, imagen } => {
                let Some(f) = self.la_foto(&pedido, medida, version).filter(|f| f.textura.borrow().is_none()) else { return };
                let fallo = match imagen {
                    Ok(pixeles) => {
                        self.gl.suelto();
                        *f.textura.borrow_mut() = Some(self.gl.textura(&pixeles, medida.0, medida.1));
                        None
                    }
                    Err(e) => Some(e),
                };
                self.lista(&Fuente::Imagen(f), fallo)
            }
            Llegada::Cuadro { pedido, medida, imagen } => {
                let Some(p) = self.peliculas.iter().filter_map(Weak::upgrade).find(|p| p.pedido == pedido && p.medida == medida) else { return };
                if p.video.borrow().textura().is_some() {
                    return;
                }
                self.gl.suelto();
                *p.primero.borrow_mut() = Some(self.gl.textura(&imagen, medida.0, medida.1));
                self.lista(&Fuente::Video(p), None)
            }
        };
        if listos {
            self.estrenar();
        }
    }

    /// Pone los lotes que ya están completos, todos sus monitores a la vez.
    fn estrenar(&mut self) {
        let cursor = if self.lotes.iter().any(|l| l.faltan.is_empty() && l.cambio.is_some()) { self.cursor() } else { None };
        while let Some(i) = self.lotes.iter().position(|l| l.faltan.is_empty()) {
            let lote = self.lotes.remove(i);
            // Uno pedido antes que llegue más tarde ya no puede taparlo.
            let suyos: Vec<String> = lote.listas.iter().map(|(m, _, _)| m.clone()).collect();
            self.lotes[..i].iter_mut().for_each(|l| l.olvidar(&suyos));
            for (monitor, ruta, fuente) in lote.listas {
                if let Some(c) = self.capas.iter_mut().find(|c| c.nombre == monitor) {
                    c.ruta = Some(ruta);
                    c.fallo = None;
                    c.despues = None;
                    c.fondos.poner(fuente, lote.cambio, origen(&self.salidas, &c.salida, cursor));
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
                listos |= self.lista(&Fuente::Video(p.clone()), fallo);
            }
            if cambio {
                let suyo = Fuente::Video(p);
                for i in 0..self.capas.len() {
                    let c = &self.capas[i];
                    if c.fondos.todos().any(|f| f.es(&suyo)) {
                        self.dibujar(i);
                    }
                }
            }
        }
        if listos {
            self.estrenar();
        }
    }

    /// Una imagen o un vídeo ya tiene algo que enseñar, o no lo tendrá. Devuelve si algún lote lo esperaba.
    fn lista(&mut self, fuente: &Fuente, fallo: Option<String>) -> bool {
        let mut esperado = false;
        for l in &mut self.lotes {
            let suyos: Vec<String> = l.listas.iter().filter(|(_, _, f)| f.es(fuente)).map(|(m, _, _)| m.clone()).collect();
            let antes = l.faltan.len();
            l.faltan.retain(|(m, _)| !suyos.contains(m));
            esperado |= l.faltan.len() != antes;
            if let Some(e) = &fallo
                && !suyos.is_empty()
            {
                // Se queda el fondo que había.
                no_se_pudo(&mut self.capas, &suyos, &l.espera, fuente.ruta(), e);
                l.listas.retain(|(m, _, _)| !suyos.contains(m));
            }
        }
        esperado
    }

    /// Un vídeo que nadie ve (pantalla bloqueada, juego en pantalla completa, monitor apagado) no se decodifica.
    fn revisar_pausas(&mut self) {
        for p in self.peliculas.iter().filter_map(Weak::upgrade) {
            let fuente = Fuente::Video(p.clone());
            let suya = |c: &&Capa| c.fondos.todos().chain(c.despues.as_ref().map(|d| &d.0)).any(|f| f.es(&fuente));
            let en_lote = self.lotes.iter().any(|l| l.listas.iter().any(|(_, _, f)| f.es(&fuente)));
            let visible = en_lote || self.capas.iter().filter(suya).any(|c| !self.tapados.contains(&c.nombre) && c.esperando.is_none_or(|t| t.elapsed() < TAPADO));
            p.video.borrow().pausar(self.pausa || self.bloqueada || !visible);
        }
    }

    /// Si algo depende de las ventanas o del escritorio: un vídeo o un pase, que paran si los tapan, o los efectos.
    fn importa_hyprland(&self) -> bool {
        let a = &self.ajustes;
        a.desenfoque > 0 || a.sombra > 0 || a.deslizar > 0 || a.raton > 0 || !self.pases.is_empty() || self.peliculas.iter().any(|p| p.strong_count() > 0)
    }

    /// Pone al día lo que depende de las ventanas y del escritorio que se ve.
    fn mirar_escritorios(&mut self) {
        self.al_dia = self.importa_hyprland();
        if !self.al_dia {
            self.tapados.clear();
            self.capas.iter_mut().for_each(|c| c.efecto = Suave::en(0.0, c.efecto.dura));
            return;
        }
        let vistas = hypr::mirar();
        self.tapados = vistas.iter().filter(|(_, v)| v.tapado).map(|(m, _)| m.clone()).collect();
        let efectos = self.ajustes.desenfoque > 0 || self.ajustes.sombra > 0;
        for i in 0..self.capas.len() {
            let c = &mut self.capas[i];
            let Some(v) = vistas.get(&c.nombre) else { continue };
            let sobra = Margen::de(&self.ajustes, c.medida).escritorio;
            let mueve = match v.sitio.map(|x| en_pixeles(x, sobra.0.max(sobra.1))) {
                Some(x) if self.ajustes.deslizar > 0 && c.fondos.actual().is_some() => c.sitio.ir(x, self.ajustes.dura_deslizar),
                Some(x) => {
                    c.sitio = Muelle::en(x);
                    false
                }
                None => false,
            };
            if mueve | c.efecto.ir((efectos && v.ventanas) as u8 as f32) {
                self.dibujar(i);
            }
        }
        self.revisar_pausas();
    }

    fn cursor(&self) -> Option<(f32, f32)> {
        self.ajustes.desde_cursor.then(hypr::cursor)?
    }

    // ---- cursor

    fn vigilar_cursor(&mut self) {
        if self.ajustes.raton == 0 || self.vigilado {
            return;
        }
        let reloj = Timer::immediate();
        self.vigilado = self
            .bucle
            .insert_source(reloj, |_, _, app: &mut App| {
                if app.ajustes.raton == 0 {
                    app.vigilado = false;
                    app.rastro = Rastro::default();
                    app.capas.iter_mut().for_each(|c| (c.raton, c.con_raton) = ([Muelle::en(0.5); 2], false));
                    return TimeoutAction::Drop;
                }
                if app.bloqueada || app.capas.iter().all(|c| app.tapados.contains(&c.nombre)) {
                    return TimeoutAction::ToDuration(REVISION);
                }
                for i in app.seguir_cursor() {
                    app.dibujar(i);
                }
                let quieto = app.rastro.quieto(Instant::now(), Duration::from_secs_f32(app.ajustes.espera_raton));
                TimeoutAction::ToDuration(if quieto { CURSOR_QUIETO } else { CURSOR_MOVIDO })
            })
            .is_ok();
    }

    /// Mira dónde está el cursor y hacia dónde lleva eso a cada fondo. Devuelve los que empiezan a moverse o cambian de rumbo.
    fn seguir_cursor(&mut self) -> Vec<usize> {
        let espera = Duration::from_secs_f32(self.ajustes.espera_raton);
        if let Some(donde) = hypr::cursor() {
            self.rastro.apuntar(Instant::now(), donde);
        }
        let ahora = Instant::now();
        let quieto = self.rastro.quieto(ahora, espera);
        let Some(cursor) = ahora.checked_sub(espera).and_then(|t| self.rastro.en(t)) else { return Vec::new() };
        let mut cambian = Vec::new();
        for (i, c) in self.capas.iter_mut().enumerate() {
            let Some((x, y)) = en_el_monitor(&self.salidas, &c.salida, cursor) else { continue };
            let dentro = (0.0..1.0).contains(&x) && (0.0..1.0).contains(&y);
            // Al salir se queda en el borde por el que se fue.
            if !(dentro || c.con_raton) || self.tapados.contains(&c.nombre) {
                continue;
            }
            c.con_raton = dentro;
            let sobra = Margen::de(&self.ajustes, c.medida).raton;
            let mut cambia = false;
            for (muelle, x, sobra) in [(0, x, sobra.0), (1, y, sobra.1)].map(|(e, x, s)| (e, x.clamp(0.0, 1.0), s)) {
                // Parado, en un píxel entero, para que la imagen quede nítida.
                let x = if quieto || !dentro { en_pixeles(x, sobra) } else { x };
                cambia |= c.raton[muelle].ir(x, self.ajustes.dura_raton);
            }
            if cambia {
                cambian.push(i);
            }
        }
        cambian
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
        c.fondos.acabar_las_hechas();
        if c.fondos.entran.is_empty()
            && let Some((fuente, cambio, origen)) = c.despues.take()
        {
            c.fondos.poner(fuente, Some(cambio), origen);
        }
        let Some(lienzo) = &mut c.lienzo else { return };
        if c.fondos.actual().and_then(Fuente::textura).is_none() {
            return;
        }
        let se_mueve = !c.sitio.quieto() || c.raton.iter().any(|m| !m.quieto());
        c.sucia = se_mueve || !c.efecto.quieto() || !c.fondos.entran.is_empty();
        let s = c.capa.wl_surface();
        s.frame(&self.qh, FrameCallbackData(s.clone()));
        let (medida, margen) = (c.medida, Margen::de(&self.ajustes, c.medida));
        let lugar = margen.lugar(c.sitio.valor(), [c.raton[0].valor(), c.raton[1].valor()], !se_mueve);
        let nivel = |f: &Fuente, paso, avance, origen| {
            Some(Nivel { textura: f.textura()?, corte: corte(medida, f.medida(), margen.con(medida), lugar), paso, avance, origen })
        };
        let base = c.fondos.base.as_ref().and_then(|f| nivel(f, Paso::Fundido, 1.0, (0.5, 0.5)));
        let negro = nivel(&Fuente::Imagen(self.negro.clone()), Paso::Fundido, 1.0, (0.5, 0.5));
        let entran = c.fondos.entran.iter().filter_map(|e| nivel(&e.fondo, e.cambio.paso, curva(e.va().min(1.0)), e.origen));
        let cuadro = Cuadro {
            niveles: base.or(negro).into_iter().chain(entran).collect(),
            efecto: c.efecto.valor(),
            desenfoque: self.ajustes.desenfoque as f32 / 100.0,
            sombra: self.ajustes.sombra as f32 / 100.0,
        };
        match self.gl.dibujar(lienzo, &cuadro) {
            Ok(()) => c.esperando = Some(Instant::now()),
            Err(e) => eprintln!("papples: {e}"),
        }
    }

    fn indice(&self, s: &wl_surface::WlSurface) -> Option<usize> {
        self.capas.iter().position(|c| c.capa.wl_surface() == s)
    }
}

/// Lo apunta en esos monitores y se lo dice a quien lo pidió, si sigue esperando.
fn no_se_pudo(capas: &mut [Capa], monitores: &[String], espera: &Option<Rc<Espera>>, ruta: &Path, porque: &str) {
    let que = format!("{}: {porque}", ruta.display());
    eprintln!("papples: {que}");
    for c in capas.iter_mut().filter(|c| monitores.contains(&c.nombre)) {
        c.fallo = Some(que.clone());
    }
    if let Some(e) = espera {
        e.fallo(que);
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

/// Los píxeles de más que lleva un fondo para poder moverse, a lo ancho y a lo alto.
#[derive(Clone, Copy)]
struct Margen {
    escritorio: (u32, u32),
    raton: (u32, u32),
}

impl Margen {
    fn de(a: &Ajustes, (ancho, alto): (u32, u32)) -> Self {
        let escritorio = if a.en_vertical { (0, alto * a.deslizar / 100) } else { (ancho * a.deslizar / 100, 0) };
        Self { escritorio, raton: (ancho * a.raton / 100, alto * a.raton / 100) }
    }

    fn con(&self, (ancho, alto): (u32, u32)) -> (u32, u32) {
        (ancho + self.escritorio.0 + self.raton.0, alto + self.escritorio.1 + self.raton.1)
    }

    /// Qué parte de lo que sobra queda a la izquierda y arriba, sumando los dos movimientos.
    fn lugar(&self, sitio: f32, raton: [f32; 2], quieto: bool) -> (f32, f32) {
        let uno = |escritorio: u32, de_raton: u32, raton: f32| {
            let total = escritorio + de_raton;
            if total == 0 {
                return 0.5;
            }
            let x = ((sitio * escritorio as f32 + raton * de_raton as f32) / total as f32).clamp(0.0, 1.0);
            if quieto { en_pixeles(x, total) } else { x }
        };
        (uno(self.escritorio.0, self.raton.0, raton[0]), uno(self.escritorio.1, self.raton.1, raton[1]))
    }
}

/// El lugar más cercano en el que la imagen cae en píxeles enteros.
fn en_pixeles(x: f32, sobra: u32) -> f32 {
    if sobra == 0 { x } else { (x * sobra as f32).round() / sobra as f32 }
}

/// La parte de una textura que se ve: cuánto a lo ancho y a lo alto, y desde dónde. Si no es la `esperada` (se está
/// preparando otra), se ve todo lo que cabe con la forma del monitor.
fn corte(monitor: (u32, u32), textura: (u32, u32), esperada: (u32, u32), lugar: (f32, f32)) -> [f32; 4] {
    if textura.0 <= 1 {
        return [1.0, 1.0, 0.0, 0.0];
    }
    let (ancho, alto) = if textura == esperada {
        (monitor.0 as f32 / textura.0 as f32, monitor.1 as f32 / textura.1 as f32)
    } else {
        let forma = (monitor.0 as f32 * textura.1 as f32) / (monitor.1 as f32 * textura.0 as f32);
        (forma.min(1.0), (1.0 / forma).min(1.0))
    };
    [ancho, alto, (1.0 - ancho) * lugar.0, (1.0 - alto) * lugar.1]
}

/// Dónde cae el cursor en un monitor, de 0 a 1. En los demás, el borde que le quede más cerca.
fn origen(salidas: &OutputState, salida: &wl_output::WlOutput, cursor: Option<(f32, f32)>) -> (f32, f32) {
    cursor.and_then(|c| en_el_monitor(salidas, salida, c)).map_or((0.5, 0.5), |(x, y)| (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
}

/// Un punto de todo el escritorio, medido en un monitor: de 0 a 1 si está dentro.
fn en_el_monitor(salidas: &OutputState, salida: &wl_output::WlOutput, (cx, cy): (f32, f32)) -> Option<(f32, f32)> {
    let info = salidas.info(salida)?;
    let ((x, y), (w, h)) = (info.logical_position?, info.logical_size.filter(|m| m.0 > 0 && m.1 > 0)?);
    Some(((cx - x as f32) / w as f32, (cy - y as f32) / h as f32))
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
        self.medir(i, (c.new_size.0.max(1), c.new_size.1.max(1)));
    }
}

impl App {
    /// Ajusta un monitor a su tamaño. Pasa al aparecer y cada vez que cambian su resolución, su escala o su giro.
    fn medir(&mut self, i: usize, logica: (u32, u32)) {
        let info = self.salidas.info(&self.capas[i].salida);
        let capa = &mut self.capas[i];
        capa.logica = logica;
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
        if let Some(p) = self.le_toca(&nombre) {
            let espera = self.estreno.clone();
            self.poner(vec![(nombre, p)], None, espera.as_ref());
        }
        if self.capas.iter().all(|c| c.medida.0 > 0) {
            self.estreno = None;
        }
        self.mirar_escritorios();
    }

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
        if self.capas[i].raton.iter().any(|m| !m.quieto()) {
            // La posición de ahora mismo, para que cada cuadro lleve la suya.
            for j in self.seguir_cursor() {
                if j != i {
                    self.dibujar(j);
                }
            }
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
            logica: (0, 0),
            medida: (0, 0),
            lienzo: None,
            ruta: None,
            fallo: None,
            fondos: Pila { base: None, entran: Vec::new() },
            sitio: Muelle::en(0.5),
            raton: [Muelle::en(0.5); 2],
            con_raton: false,
            efecto: Suave::en(0.0, 0.35),
            despues: None,
            esperando: None,
            sucia: false,
        });
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, salida: wl_output::WlOutput) {
        // Otra resolución con la misma medida lógica no trae ningún otro aviso.
        if let Some(i) = self.capas.iter().position(|c| c.salida == salida && c.logica.0 > 0) {
            self.medir(i, self.capas[i].logica);
        }
    }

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
    use super::*;

    #[test]
    fn solo_se_desliza_lo_que_sobra() {
        let con = |deslizar, en_vertical, raton| Margen::de(&Ajustes { deslizar, en_vertical, raton, ..Default::default() }, (1000, 500));
        // Lo que se ve, en píxeles de la imagen.
        let ve = |m: Margen, sitio, raton| {
            let t = m.con((1000, 500));
            let c = corte((1000, 500), t, t, m.lugar(sitio, raton, true));
            [c[0] * t.0 as f32, c[1] * t.1 as f32, c[2] * t.0 as f32, c[3] * t.1 as f32].map(|x| x.round() as u32)
        };
        assert_eq!(ve(con(0, false, 0), 1.0, [1.0, 1.0]), [1000, 500, 0, 0]);
        assert_eq!(ve(con(20, false, 0), 1.0, [0.0, 0.0]), [1000, 500, 200, 0]);
        assert_eq!(ve(con(20, true, 0), 0.5, [0.0, 0.0]), [1000, 500, 0, 50]);
        // Cursor arriba a la derecha: se ve la esquina de arriba a la derecha, así que el fondo va abajo a la izquierda.
        assert_eq!(ve(con(0, false, 10), 0.5, [1.0, 0.0]), [1000, 500, 100, 0]);
        // Los dos se suman, y aunque un muelle se pasara un poco, no se sale de la imagen.
        assert_eq!(ve(con(20, true, 10), 1.0, [0.5, 1.0]), [1000, 500, 50, 150]);
        assert_eq!(ve(con(20, false, 10), 1.1, [1.1, -0.1]), [1000, 500, 300, 0]);
        // Con una de otra medida, todo lo que cabe; el negro, entero.
        assert_eq!(corte((1000, 500), (2000, 1000), (1100, 550), (1.0, 1.0)), [1.0, 1.0, 0.0, 0.0]);
        assert_eq!(corte((1920, 1080), (1, 1), (1920, 1080), (1.0, 1.0)), [1.0, 1.0, 0.0, 0.0]);
    }

    #[test]
    fn el_rastro_sigue_al_cursor_con_retraso() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut r = Rastro::default();
        assert!(r.en(ms(0)).is_none());
        for (t, x) in [(0, 0.0), (50, 0.0), (500, 0.0), (510, 10.0), (520, 30.0), (600, 30.0)] {
            r.apuntar(ms(t), (x, 0.0));
        }
        assert!(!r.quieto(ms(600), Duration::ZERO) && r.quieto(ms(700), Duration::ZERO) && !r.quieto(ms(700), Duration::from_millis(100)));
        // La parada no cuenta como parte del camino.
        let va: Vec<f32> = [100, 499, 505, 510, 515, 560, 900].map(|t| r.en(ms(t)).unwrap().0).into();
        assert!(va.iter().zip([0.0, 0.0, 5.0, 10.0, 20.0, 30.0, 30.0]).all(|(a, b)| (a - b).abs() < 0.01), "{va:?}");
        assert!(r.puntos.len() <= 2);
    }

    #[test]
    fn seguir_algo_que_se_mueve_es_suave() {
        // Un destino a 60 pasos por segundo, dibujado a 240: el fondo no tiene que notar los escalones.
        let (mut m, mut antes, mut pasos) = (Muelle::en(0.0), 0.0, Vec::new());
        for i in 0..240 {
            let (donde, velocidad) = m.a_los(1.0 / 240.0);
            m.salir(donde, velocidad, (i / 4) as f32 / 60.0, 0.4);
            pasos.push(donde - antes);
            antes = donde;
        }
        let ritmo = &pasos[120..];
        let (menor, mayor) = ritmo.iter().fold((f32::MAX, 0.0f32), |(a, b), &x| (a.min(x), b.max(x)));
        assert!(menor > 0.0 && mayor / menor < 1.1, "{menor} {mayor}");
    }

    #[test]
    fn el_muelle_no_da_tirones() {
        let mut m = Muelle::en(0.0);
        m.salir(0.0, 0.0, 1.0, 0.8);
        let puntos: Vec<f32> = (0..=80).map(|i| m.a_los(i as f32 / 100.0).0).collect();
        assert!(puntos.windows(2).all(|p| p[1] >= p[0]) && puntos[1] < 0.01 && (puntos[80] - 0.99).abs() < 0.002);
        // Cambiar de idea a medio camino no cambia ni el lugar ni la velocidad de ese instante.
        let (donde, velocidad) = m.a_los(0.2);
        let mut otro = m;
        otro.salir(donde, velocidad, 0.0, 0.8);
        let (d, v) = otro.a_los(0.0);
        assert!((d - donde).abs() < 1e-4 && (v - velocidad).abs() < 1e-3 && velocidad > 0.5);
        assert!(otro.a_los(2.0).0.abs() < 1e-3);
    }

    fn pila(dura: &[f32]) -> Pila<usize> {
        let mut p = Pila { base: Some(0), entran: Vec::new() };
        dura.iter().enumerate().for_each(|(i, d)| p.poner(i + 1, Some(Cambio { paso: Paso::Onda, dura: *d }), (0.5, 0.5)));
        p
    }

    fn ahora(p: &Pila<usize>) -> Vec<usize> {
        p.todos().copied().collect()
    }

    #[test]
    fn las_transiciones_seguidas_van_a_la_vez() {
        let mut p = pila(&[60.0, 60.0, 60.0]);
        p.acabar_las_hechas();
        assert_eq!((ahora(&p), p.actual()), (vec![0, 1, 2, 3], Some(&3)));
        // Al acabar una, sobra lo que tapa, aunque lo de debajo no hubiera acabado; lo de encima sigue.
        p.entran[1].inicio -= Duration::from_secs(61);
        p.acabar_las_hechas();
        assert_eq!((ahora(&p), p.base), (vec![2, 3], Some(2)));
        // Sin transición se corta todo.
        p.poner(9, None, (0.5, 0.5));
        assert_eq!(ahora(&p), [9]);
    }

    #[test]
    fn no_se_guardan_infinitas() {
        let p = pila(&[60.0; 25]);
        assert_eq!((p.entran.len(), p.base, p.actual()), (A_LA_VEZ, Some(15), Some(&25)));
        let mut vacia = Pila { base: None, entran: Vec::new() };
        vacia.poner(1, None, (0.5, 0.5));
        assert!(vacia.base.is_none() && vacia.entran[0].cambio.paso == Paso::Fundido);
    }

    #[test]
    fn la_curva_va_de_0_a_1_sin_retroceder() {
        assert!(super::curva(0.0) < 0.001 && super::curva(1.0) > 0.999);
        let puntos: Vec<f32> = (0..=50).map(|i| super::curva(i as f32 / 50.0)).collect();
        assert!(puntos.windows(2).all(|p| p[1] >= p[0]));
    }
}
