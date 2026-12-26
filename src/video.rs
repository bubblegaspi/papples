//! Un vídeo en bucle, sin sonido, dibujado por libmpv en una textura.
//!
//! Conectar mpv con la tarjeta gráfica, y soltarlo, tarda unos 100-200 ms. Por eso cada vídeo vive en su
//! hilo, con un contexto de OpenGL que comparte texturas con el que dibuja, y nadie lo espera: hay tres
//! texturas, una a la vista, otra con el último cuadro y otra en la que se está pintando.
//!
//! De una imagen fija que solo sabe abrir mpv (AVIF, JXL…) queda la textura: lo demás se cierra enseguida.

use glow::HasContext;
use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};

#[repr(C)]
struct Parametro {
    tipo: c_int,
    datos: *mut c_void,
}

#[repr(C)]
struct Evento {
    id: c_int,
    error: c_int,
    respuesta: u64,
    datos: *mut c_void,
}

#[repr(C)]
struct InicioGl {
    buscar: extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    datos: *mut c_void,
}

#[repr(C)]
struct Fbo {
    fbo: c_int,
    ancho: c_int,
    alto: c_int,
    formato: c_int,
}

type Aviso = extern "C" fn(*mut c_void);

#[link(name = "mpv")]
unsafe extern "C" {
    fn mpv_create() -> *mut c_void;
    fn mpv_initialize(m: *mut c_void) -> c_int;
    fn mpv_terminate_destroy(m: *mut c_void);
    fn mpv_error_string(e: c_int) -> *const c_char;
    fn mpv_set_option_string(m: *mut c_void, nombre: *const c_char, valor: *const c_char) -> c_int;
    fn mpv_set_property_string(m: *mut c_void, nombre: *const c_char, valor: *const c_char) -> c_int;
    fn mpv_get_property_string(m: *mut c_void, nombre: *const c_char) -> *mut c_char;
    fn mpv_free(p: *mut c_void);
    fn mpv_command(m: *mut c_void, orden: *const *const c_char) -> c_int;
    fn mpv_wait_event(m: *mut c_void, espera: f64) -> *mut Evento;
    fn mpv_set_wakeup_callback(m: *mut c_void, f: Option<Aviso>, datos: *mut c_void);
    fn mpv_render_context_create(r: *mut *mut c_void, m: *mut c_void, p: *mut Parametro) -> c_int;
    fn mpv_render_context_set_update_callback(r: *mut c_void, f: Option<Aviso>, datos: *mut c_void);
    fn mpv_render_context_update(r: *mut c_void) -> u64;
    fn mpv_render_context_render(r: *mut c_void, p: *mut Parametro) -> c_int;
    fn mpv_render_context_free(r: *mut c_void);
}

const API: c_int = 1;
const INICIO_GL: c_int = 2;
const FBO: c_int = 3;
const VOLTEAR: c_int = 4;
const ESPERAR: c_int = 12;
const EVENTO_FIN: c_int = 7;
const EVENTO_EN_MARCHA: c_int = 21;
const HAY_CUADRO: u64 = 1;

/// Cómo busca este programa las funciones de OpenGL.
pub type Buscar = fn(&str) -> *const c_void;
type Avisar = Box<dyn Fn() + Send + Sync>;

/// Lo que necesita un vídeo de quien lo usa.
pub struct Encargo {
    pub ruta: PathBuf,
    pub ancho: u32,
    pub alto: u32,
    /// Qué parte se queda si no cabe entero, de 0 a 1; el centro es 0.5.
    pub foco: (f32, f32),
    /// Segundo en el que empieza la primera vuelta; las demás son enteras.
    pub desde: f64,
    pub buscar: Buscar,
    /// Activa, en el hilo del vídeo, un contexto que comparta texturas con el de quien dibuja.
    pub activar: Box<dyn FnOnce() -> Result<(), String> + Send>,
    /// Se llama desde otro hilo cuando `Video::tomar` puede tener algo nuevo.
    pub avisar: Avisar,
    /// Recibe los píxeles RGBA del primer cuadro, si se piden.
    pub primero: Option<Box<dyn FnOnce(Vec<u8>) + Send>>,
}

#[derive(Clone, Debug, Default)]
pub struct Datos {
    pub segundo: f64,
    pub pausado: bool,
    pub decodifica: Option<String>,
    pub perdidos: Option<String>,
}

enum Mensaje {
    Mirar,
    Pausar(bool),
    Cerrar,
}

/// Una textura y lo que hay que esperar en la tarjeta antes de usarla.
type Turno = (glow::Texture, Option<Valla>);

struct Valla(glow::Fence);
// SAFETY: una valla es del grupo de contextos que comparten objetos; cualquiera de sus hilos la puede usar.
unsafe impl Send for Valla {}

impl Valla {
    /// # Safety
    /// El contexto de `gl` tiene que estar activo.
    unsafe fn nueva(gl: &glow::Context) -> Option<Self> {
        unsafe {
            let v = gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0).ok().map(Self);
            gl.flush();
            v
        }
    }
}

#[derive(Default)]
struct Comun {
    nuevo: Option<Turno>,
    libres: Vec<Turno>,
    fallo: Option<String>,
    datos: Datos,
    /// Era una imagen: su hilo ya terminó, y su única textura es del `Video`.
    fija: bool,
    /// El `Video` ya no está.
    cerrado: bool,
}

fn abrir(c: &Mutex<Comun>) -> MutexGuard<'_, Comun> {
    c.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Video {
    gl: Arc<glow::Context>,
    comun: Arc<Mutex<Comun>>,
    mensajes: Sender<Mensaje>,
    frente: Option<glow::Texture>,
    pausado: Cell<bool>,
}

impl Video {
    /// `gl` es el contexto de quien dibuja, que tiene que estar activo al llamar a `tomar`.
    pub fn nuevo(gl: Arc<glow::Context>, encargo: Encargo) -> Self {
        let comun = Arc::new(Mutex::new(Comun::default()));
        let (mensajes, recibir) = mpsc::channel();
        let (suyo, avisos) = (comun.clone(), mensajes.clone());
        std::thread::spawn(move || proyectar(encargo, &suyo, avisos, &recibir));
        Self { gl, comun, mensajes, frente: None, pausado: Cell::new(false) }
    }

    /// Pone delante el último cuadro. Devuelve si cambió.
    pub fn tomar(&mut self) -> bool {
        let mut comun = abrir(&self.comun);
        let Some((textura, valla)) = comun.nuevo.take() else { return false };
        // SAFETY: contexto activo. Las esperas ocurren en la tarjeta, no aquí.
        unsafe {
            esperar(&self.gl, valla);
            if let Some(vieja) = self.frente.replace(textura) {
                comun.libres.push((vieja, Valla::nueva(&self.gl)));
            }
        }
        true
    }

    /// El cuadro que está delante. La primera fila es la de arriba.
    pub fn textura(&self) -> Option<glow::Texture> {
        self.frente
    }

    pub fn fallo(&self) -> Option<String> {
        abrir(&self.comun).fallo.clone()
    }

    /// Si aún no hay ningún cuadro, se pausa al llegar el primero.
    pub fn pausar(&self, si: bool) {
        if self.pausado.replace(si) != si {
            let _ = self.mensajes.send(Mensaje::Pausar(si));
        }
    }

    /// Cómo iba hace como mucho unos cuadros.
    pub fn datos(&self) -> Datos {
        abrir(&self.comun).datos.clone()
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        let _ = self.mensajes.send(Mensaje::Cerrar);
        let mut comun = abrir(&self.comun);
        comun.cerrado = true;
        if comun.fija {
            let nueva = comun.nuevo.take().map(|(textura, _)| textura);
            // SAFETY: como en `tomar`: es el hilo de quien dibuja, con su contexto activo.
            unsafe { self.frente.take().into_iter().chain(nueva).for_each(|t| self.gl.delete_texture(t)) }
        }
    }
}

/// # Safety
/// El contexto de `gl` tiene que estar activo y compartir objetos con el que creó la valla.
unsafe fn esperar(gl: &glow::Context, valla: Option<Valla>) {
    if let Some(Valla(v)) = valla {
        unsafe {
            gl.wait_sync(v, 0, glow::TIMEOUT_IGNORED);
            gl.delete_sync(v);
        }
    }
}

/// El hilo de un vídeo.
fn proyectar(encargo: Encargo, comun: &Mutex<Comun>, avisos: Sender<Mensaje>, recibir: &Receiver<Mensaje>) {
    let Encargo { ruta, ancho, alto, foco, desde, buscar, activar, avisar, mut primero } = encargo;
    let fallar = |e: String| {
        abrir(comun).fallo = Some(e);
        avisar();
    };
    let mirar = Box::new(move || {
        let _ = avisos.send(Mensaje::Mirar);
    });
    // SAFETY: `activar` deja un contexto activo en este hilo, del que no sale.
    let motor = activar().and_then(|()| Motor::nuevo(unsafe { glow::Context::from_loader_function(buscar) }, buscar, &ruta, (ancho, alto), foco, desde, mirar));
    let mut motor = match motor {
        Ok(m) => m,
        Err(e) => return fallar(e),
    };
    abrir(comun).libres = motor.lienzos.iter().map(|l| (l.0, None)).collect();
    let (mut pausa, mut empezo, mut cuadros) = (false, false, 0u32);
    while let Ok(primer_mensaje) = recibir.recv() {
        let mut mirar = false;
        for m in std::iter::once(primer_mensaje).chain(recibir.try_iter()) {
            match m {
                Mensaje::Mirar => mirar = true,
                Mensaje::Pausar(si) => {
                    pausa = si;
                    if empezo {
                        motor.pausar(si);
                        abrir(comun).datos = motor.datos(si);
                    }
                }
                Mensaje::Cerrar => return,
            }
        }
        if !mirar {
            continue;
        }
        if let Some(e) = motor.sucesos() {
            fallar(e);
        }
        if !motor.hay_cuadro() {
            continue;
        }
        // De las tres, como mucho una está delante y otra es la nueva.
        let Some((textura, valla)) = abrir(comun).libres.pop() else { continue };
        // SAFETY: el contexto de este hilo está activo.
        unsafe { esperar(&motor.gl, valla) };
        if !motor.pintar(textura) {
            abrir(comun).libres.push((textura, None));
            continue;
        }
        if let Some(entregar) = primero.take() {
            entregar(motor.copiar(textura));
        }
        // SAFETY: igual que arriba.
        let valla = unsafe { Valla::nueva(&motor.gl) };
        if !empezo && motor.es_fija() {
            let mut c = abrir(comun);
            if !c.cerrado {
                motor.queda = Some(textura);
                (c.fija, c.nuevo) = (true, Some((textura, valla)));
                c.libres.clear();
                drop(c);
                avisar();
            }
            return;
        }
        let datos = (cuadros % 15 == 0).then(|| motor.datos(pausa));
        cuadros = cuadros.wrapping_add(1);
        {
            let mut c = abrir(comun);
            if let Some(d) = datos {
                c.datos = d;
            }
            if let Some(sin_ver) = c.nuevo.replace((textura, valla)) {
                c.libres.push(sin_ver);
            }
        }
        if !empezo {
            empezo = true;
            motor.volver_al_principio();
            motor.pausar(pausa);
        }
        avisar();
    }
}

struct Motor {
    mpv: *mut c_void,
    dibujo: *mut c_void,
    gl: glow::Context,
    lienzos: [(glow::Texture, glow::Framebuffer); 3],
    /// La textura que sigue haciendo falta cuando el motor se cierra.
    queda: Option<glow::Texture>,
    ancho: u32,
    alto: u32,
    en_marcha: bool,
    // Los punteros que tiene mpv apuntan aquí.
    _avisar: Box<Avisar>,
    _buscar: Box<Buscar>,
}

extern "C" fn avisado(datos: *mut c_void) {
    // SAFETY: `datos` es el `Box<Avisar>` del motor, que vive hasta después de quitar los avisos.
    unsafe { (*(datos as *const Avisar))() }
}

extern "C" fn buscar(datos: *mut c_void, nombre: *const c_char) -> *mut c_void {
    // SAFETY: `datos` es el `Box<Buscar>` del motor y `nombre`, una cadena de mpv.
    unsafe { CStr::from_ptr(nombre).to_str().map_or(std::ptr::null_mut(), |n| (*(datos as *const Buscar))(n) as *mut c_void) }
}

fn error(que: &str, codigo: c_int) -> String {
    // SAFETY: mpv devuelve una cadena fija para cualquier código.
    format!("{que}: {}", unsafe { CStr::from_ptr(mpv_error_string(codigo)) }.to_string_lossy())
}

impl Motor {
    fn nuevo(gl: glow::Context, buscar_gl: Buscar, ruta: &Path, (ancho, alto): (u32, u32), foco: (f32, f32), desde: f64, avisar: Avisar) -> Result<Self, String> {
        use std::os::unix::ffi::OsStrExt;
        let ruta = CString::new(ruta.as_os_str().as_bytes()).map_err(|_| "ruta con un carácter nulo")?;
        // mpv exige que los decimales lleven punto.
        // SAFETY: llamadas a libmpv con punteros válidos; si algo falla se destruye lo creado.
        unsafe {
            libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
            let mpv = mpv_create();
            if mpv.is_null() {
                return Err("mpv_create".into());
            }
            for (nombre, valor) in [
                (c"config", c"no"),
                (c"terminal", c"no"),
                (c"load-scripts", c"no"),
                (c"ytdl", c"no"),
                (c"osc", c"no"),
                (c"osd-level", c"0"),
                (c"input-default-bindings", c"no"),
                (c"input-vo-keyboard", c"no"),
                (c"vo", c"libmpv"),
                (c"audio", c"no"),
                (c"sub", c"no"),
                (c"loop-file", c"inf"),
                (c"image-display-duration", c"inf"),
                (c"panscan", c"1.0"),
                (c"hwdec", c"nvdec,vaapi,auto-safe"),
                // El archivo está en el disco: no hace falta tener medio vídeo en memoria.
                (c"cache", c"no"),
                (c"demuxer-max-bytes", c"24MiB"),
                (c"demuxer-max-back-bytes", c"0"),
            ] {
                // Una opción que esta versión no tenga no impide seguir.
                mpv_set_option_string(mpv, nombre.as_ptr(), valor.as_ptr());
            }
            let comienzo = CString::new(format!("{desde:.3}")).unwrap_or_default();
            mpv_set_option_string(mpv, c"start".as_ptr(), comienzo.as_ptr());
            for (nombre, f) in [(c"video-align-x", foco.0), (c"video-align-y", foco.1)] {
                let valor = CString::new(format!("{:.3}", f.clamp(0.0, 1.0) * 2.0 - 1.0)).unwrap_or_default();
                mpv_set_option_string(mpv, nombre.as_ptr(), valor.as_ptr());
            }
            let r = mpv_initialize(mpv);
            if r < 0 {
                mpv_terminate_destroy(mpv);
                return Err(error("mpv_initialize", r));
            }
            let caja_buscar = Box::new(buscar_gl);
            let mut inicio = InicioGl { buscar, datos: &raw const *caja_buscar as *mut c_void };
            let mut parametros = [
                Parametro { tipo: API, datos: c"opengl".as_ptr() as *mut c_void },
                Parametro { tipo: INICIO_GL, datos: &raw mut inicio as *mut c_void },
                Parametro { tipo: 0, datos: std::ptr::null_mut() },
            ];
            let mut dibujo = std::ptr::null_mut();
            let r = mpv_render_context_create(&mut dibujo, mpv, parametros.as_mut_ptr());
            if r < 0 {
                mpv_terminate_destroy(mpv);
                return Err(error("mpv_render_context_create", r));
            }
            let lienzos = std::array::from_fn(|_| lienzo(&gl, ancho, alto));
            let avisar = Box::new(avisar);
            let motor = Self {
                mpv,
                dibujo,
                gl,
                lienzos,
                queda: None,
                ancho,
                alto,
                en_marcha: false,
                _avisar: avisar,
                _buscar: caja_buscar,
            };
            let datos = &raw const *motor._avisar as *mut c_void;
            mpv_render_context_set_update_callback(dibujo, Some(avisado), datos);
            mpv_set_wakeup_callback(mpv, Some(avisado), datos);
            let orden = [c"loadfile".as_ptr(), ruta.as_ptr(), std::ptr::null()];
            let r = mpv_command(mpv, orden.as_ptr());
            if r < 0 { Err(error("loadfile", r)) } else { Ok(motor) }
        }
    }

    /// Atiende los avisos de mpv. Devuelve el error, si el vídeo no se puede reproducir.
    fn sucesos(&mut self) -> Option<String> {
        let mut fallo = None;
        loop {
            // SAFETY: `mpv` es válido, y el suceso lo es hasta la próxima llamada.
            let e = unsafe { &*mpv_wait_event(self.mpv, 0.0) };
            match e.id {
                0 => return fallo,
                EVENTO_EN_MARCHA => self.en_marcha = true,
                // Con el bucle infinito, terminar solo puede ser un error.
                EVENTO_FIN if !e.datos.is_null() => {
                    // SAFETY: mpv_event_end_file empieza por dos enteros: motivo y error.
                    let codigo = unsafe { *(e.datos as *const c_int).add(1) };
                    if codigo < 0 {
                        fallo = Some(error("no se puede reproducir", codigo));
                    }
                }
                _ => {}
            }
        }
    }

    fn hay_cuadro(&self) -> bool {
        // SAFETY: `dibujo` es válido.
        unsafe { mpv_render_context_update(self.dibujo) & HAY_CUADRO != 0 }
    }

    fn fbo(&self, textura: glow::Texture) -> glow::Framebuffer {
        self.lienzos.iter().find(|l| l.0 == textura).unwrap_or(&self.lienzos[0]).1
    }

    /// Pinta el cuadro actual. Devuelve si sirve: antes de estar en marcha, mpv pinta negro.
    fn pintar(&self, textura: glow::Texture) -> bool {
        let mut fbo = Fbo { fbo: self.fbo(textura).0.get() as c_int, ancho: self.ancho as c_int, alto: self.alto as c_int, formato: 0 };
        let (mut voltear, mut esperar): (c_int, c_int) = (0, 0);
        let mut parametros = [
            Parametro { tipo: FBO, datos: &raw mut fbo as *mut c_void },
            Parametro { tipo: VOLTEAR, datos: &raw mut voltear as *mut c_void },
            Parametro { tipo: ESPERAR, datos: &raw mut esperar as *mut c_void },
            Parametro { tipo: 0, datos: std::ptr::null_mut() },
        ];
        // SAFETY: los parámetros viven durante la llamada y terminan en 0.
        unsafe { mpv_render_context_render(self.dibujo, parametros.as_mut_ptr()) >= 0 && self.en_marcha }
    }

    fn copiar(&self, textura: glow::Texture) -> Vec<u8> {
        let mut pixeles = vec![0; self.ancho as usize * self.alto as usize * 4];
        // SAFETY: el búfer mide lo que se pide.
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo(textura)));
            self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            let destino = glow::PixelPackData::Slice(Some(&mut pixeles));
            self.gl.read_pixels(0, 0, self.ancho as i32, self.alto as i32, glow::RGBA, glow::UNSIGNED_BYTE, destino);
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
        pixeles
    }

    fn datos(&self, pausado: bool) -> Datos {
        Datos {
            segundo: self.propiedad(c"time-pos").and_then(|t| t.parse().ok()).unwrap_or(0.0),
            pausado,
            decodifica: self.propiedad(c"hwdec-current"),
            perdidos: self.propiedad(c"frame-drop-count"),
        }
    }

    /// Una imagen, y no un vídeo ni una animación.
    fn es_fija(&self) -> bool {
        self.propiedad(c"current-tracks/video/image").as_deref() == Some("yes")
    }

    /// Cada vuelta del bucle empieza en `start`: tras la primera, eso debe ser el principio.
    fn volver_al_principio(&self) {
        // SAFETY: `mpv` es válido.
        unsafe { mpv_set_property_string(self.mpv, c"start".as_ptr(), c"none".as_ptr()) };
    }

    fn pausar(&self, si: bool) {
        // SAFETY: `mpv` es válido.
        unsafe { mpv_set_property_string(self.mpv, c"pause".as_ptr(), if si { c"yes" } else { c"no" }.as_ptr()) };
    }

    fn propiedad(&self, nombre: &CStr) -> Option<String> {
        // SAFETY: mpv devuelve nulo o una cadena que hay que liberar con mpv_free.
        unsafe {
            let p = mpv_get_property_string(self.mpv, nombre.as_ptr());
            if p.is_null() {
                return None;
            }
            let texto = CStr::from_ptr(p).to_string_lossy().into_owned();
            mpv_free(p as *mut c_void);
            Some(texto)
        }
    }
}

impl Drop for Motor {
    fn drop(&mut self) {
        // SAFETY: en el hilo del contexto; primero se quitan los avisos y el dibujo, y después mpv.
        unsafe {
            mpv_set_wakeup_callback(self.mpv, None, std::ptr::null_mut());
            mpv_render_context_set_update_callback(self.dibujo, None, std::ptr::null_mut());
            mpv_render_context_free(self.dibujo);
            for (textura, fbo) in self.lienzos {
                self.gl.delete_framebuffer(fbo);
                if self.queda != Some(textura) {
                    self.gl.delete_texture(textura);
                }
            }
            mpv_terminate_destroy(self.mpv);
            libc::malloc_trim(0);
        }
    }
}

/// # Safety
/// El contexto de `gl` tiene que estar activo.
unsafe fn lienzo(gl: &glow::Context, ancho: u32, alto: u32) -> (glow::Texture, glow::Framebuffer) {
    unsafe {
        let textura = gl.create_texture().expect("glGenTextures");
        gl.bind_texture(glow::TEXTURE_2D, Some(textura));
        for (que, valor) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, que, valor as i32);
        }
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            ancho as i32,
            alto as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        gl.bind_texture(glow::TEXTURE_2D, None);
        let fbo = gl.create_framebuffer().expect("glGenFramebuffers");
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(textura), 0);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        (textura, fbo)
    }
}
