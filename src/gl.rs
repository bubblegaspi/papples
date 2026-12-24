//! EGL sobre Wayland y el dibujo de un fondo, o del paso de uno a otro.

use glow::HasContext;
use khronos_egl as egl;
use std::ffi::c_void;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;
use wayland_client::{Connection, Proxy, protocol::wl_surface::WlSurface};
use wayland_egl::WlEglSurface;

const EGL_PLATFORM_WAYLAND: egl::Enum = 0x31D8;

pub fn buscar(nombre: &str) -> *const c_void {
    egl::Instance::new(egl::Static).get_proc_address(nombre).map_or(std::ptr::null(), |f| f as *const c_void)
}

pub struct Gl {
    egl: egl::Instance<egl::Static>,
    pantalla: egl::Display,
    config: egl::Config,
    contexto: egl::Context,
    pub gl: Arc<glow::Context>,
    programa: glow::Program,
    vacio: glow::VertexArray,
}

/// Cómo está guardada una textura exportada.
pub struct Exportada {
    pub formato: u32,
    pub modificador: u64,
    pub paso: u32,
    pub inicio: u32,
}

struct Enviado(egl::Display, egl::Context);
// SAFETY: EGL permite usar la pantalla desde cualquier hilo, y el contexto solo lo activa quien lo recibe.
unsafe impl Send for Enviado {}

pub struct Lienzo {
    superficie: egl::Surface,
    ventana: WlEglSurface,
    ancho: u32,
    alto: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Paso {
    Fundido,
    Crecer,
    Cerrar,
    Barrido,
    Onda,
    Lado,
}

impl Paso {
    pub fn de_nombre(nombre: &str) -> Option<Self> {
        const TODOS: [Paso; 6] = [Paso::Fundido, Paso::Crecer, Paso::Cerrar, Paso::Barrido, Paso::Onda, Paso::Lado];
        Some(match nombre {
            "fade" => Self::Fundido,
            "grow" => Self::Crecer,
            "outer" => Self::Cerrar,
            "wipe" => Self::Barrido,
            "wave" => Self::Onda,
            "left" => Self::Lado,
            "random" => {
                let azar = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_micros());
                TODOS[azar as usize % TODOS.len()]
            }
            _ => return None,
        })
    }
}

const VERTICES: &str = "#version 300 es
out vec2 p;
void main() {
    p = vec2(gl_VertexID == 1 ? 2.0 : 0.0, gl_VertexID == 2 ? 2.0 : 0.0);
    gl_Position = vec4(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
}";

/// `d` va de 0 (cambia primero) a 1 (cambia al final), con el borde suavizado.
const PIXELES: &str = "#version 300 es
precision highp float;
uniform sampler2D previo, nuevo;
uniform float avance, aspecto;
uniform int paso;
in vec2 p;
out vec4 color;
void main() {
    vec2 q = (p - 0.5) * vec2(aspecto, 1.0);
    float lejos = length(vec2(aspecto, 1.0)) * 0.5, d = 0.0, borde = 0.03;
    if (paso == 1) d = length(q) / lejos;
    if (paso == 2) d = 1.0 - length(q) / lejos;
    if (paso == 3 || paso == 4) {
        vec2 dir = vec2(0.7071, -0.7071), n = vec2(0.7071, 0.7071);
        float largo = (aspecto + 1.0) * 0.7071;
        d = dot(q, dir) / largo + 0.5;
        if (paso == 4) d = (d + sin(dot(q, n) * 16.0) * 0.025 + 0.025) / 1.05;
    }
    if (paso == 5) d = p.x;
    float m = paso == 0 ? avance : smoothstep(d, d + borde, avance * (1.0 + borde));
    if (avance >= 1.0) m = 1.0;
    color = vec4(mix(texture(previo, p).rgb, texture(nuevo, p).rgb, m), 1.0);
}";

impl Gl {
    pub fn nuevo(conexion: &Connection) -> Result<Self, String> {
        let egl = egl::Instance::new(egl::Static);
        let puntero = conexion.backend().display_ptr() as *mut c_void;
        let e = |que: &str, e: egl::Error| format!("{que}: {e}");
        // SAFETY: el puntero es el wl_display de la conexión, que vive tanto como el programa.
        let pantalla = unsafe { egl.get_platform_display(EGL_PLATFORM_WAYLAND, puntero, &[egl::ATTRIB_NONE]) }
            .map_err(|x| e("eglGetPlatformDisplay", x))?;
        egl.initialize(pantalla).map_err(|x| e("eglInitialize", x))?;
        egl.bind_api(egl::OPENGL_ES_API).map_err(|x| e("eglBindAPI", x))?;
        let atributos = [
            egl::SURFACE_TYPE,
            egl::WINDOW_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_ES3_BIT,
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            egl::ALPHA_SIZE,
            0,
            egl::NONE,
        ];
        let config = egl
            .choose_first_config(pantalla, &atributos)
            .map_err(|x| e("eglChooseConfig", x))?
            .ok_or("no hay una configuración de EGL que sirva")?;
        let contexto = egl
            .create_context(pantalla, config, None, &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE])
            .map_err(|x| e("eglCreateContext", x))?;
        egl.make_current(pantalla, None, None, Some(contexto)).map_err(|x| e("eglMakeCurrent sin superficie", x))?;
        // SAFETY: el contexto está activo en este hilo, que es el único que dibuja.
        let (gl, programa, vacio) = unsafe {
            let gl = glow::Context::from_loader_function(buscar);
            let programa = programa(&gl)?;
            let vacio = gl.create_vertex_array()?;
            (gl, programa, vacio)
        };
        Ok(Self { egl, pantalla, config, contexto, gl: Arc::new(gl), programa, vacio })
    }

    /// Contexto activo sin ninguna superficie: para texturas y vídeo.
    pub fn suelto(&self) {
        if let Err(e) = self.egl.make_current(self.pantalla, None, None, Some(self.contexto)) {
            eprintln!("papples: eglMakeCurrent: {e}");
        }
    }

    /// Crea un contexto que comparte texturas con este. Lo devuelto lo activa en el hilo que lo llame,
    /// y lo destruye cuando ese hilo termina.
    pub fn compartido(&self) -> Result<impl FnOnce() -> Result<(), String> + Send + 'static, String> {
        let (pantalla, config) = (self.pantalla, self.config);
        let contexto = self
            .egl
            .create_context(pantalla, config, Some(self.contexto), &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE])
            .map_err(|e| format!("eglCreateContext compartido: {e}"))?;
        let enviado = Enviado(pantalla, contexto);
        Ok(move || {
            let enviado = enviado; // entero, y no sus partes, que por separado no pueden cambiar de hilo
            let Enviado(pantalla, contexto) = enviado;
            let egl = egl::Instance::new(egl::Static);
            egl.bind_api(egl::OPENGL_ES_API).map_err(|e| e.to_string())?;
            let r = egl.make_current(pantalla, None, None, Some(contexto)).map_err(|e| format!("eglMakeCurrent en el hilo: {e}"));
            // Un contexto en uso se destruye de verdad cuando deja de estar activo: al acabar el hilo.
            let _ = egl.destroy_context(pantalla, contexto);
            r
        })
    }

    /// Hace que otro proceso pueda usar una textura: su descripción y el archivo que la representa.
    pub fn exportar(&self, textura: glow::Texture) -> Result<(Exportada, OwnedFd), String> {
        type Preguntar = extern "system" fn(*mut c_void, *mut c_void, *mut i32, *mut i32, *mut u64) -> u32;
        type Exportar = extern "system" fn(*mut c_void, *mut c_void, *mut i32, *mut i32, *mut i32) -> u32;
        let (preguntar, exportar) = (buscar("eglExportDMABUFImageQueryMESA"), buscar("eglExportDMABUFImageMESA"));
        if preguntar.is_null() || exportar.is_null() {
            return Err("falta EGL_MESA_image_dma_buf_export".into());
        }
        // SAFETY: son las funciones de la extensión, con su firma; y el nombre de la textura es válido.
        let (preguntar, exportar, origen) = unsafe {
            let origen = egl::ClientBuffer::from_ptr(textura.0.get() as usize as *mut c_void);
            (std::mem::transmute::<*const c_void, Preguntar>(preguntar), std::mem::transmute::<*const c_void, Exportar>(exportar), origen)
        };
        const TEXTURA_2D: egl::Enum = 0x30B1;
        let imagen = self
            .egl
            .create_image(self.pantalla, self.contexto, TEXTURA_2D, origen, &[egl::ATTRIB_NONE])
            .map_err(|e| format!("eglCreateImage: {e}"))?;
        let (pantalla, puntero) = (self.pantalla.as_ptr(), imagen.as_ptr());
        let (mut formato, mut planos, mut modificador) = (0, 0, 0);
        if preguntar(pantalla, puntero, &mut formato, &mut planos, &mut modificador) == 0 || planos != 1 {
            return Err(format!("textura que no se puede exportar ({planos} planos)"));
        }
        let (mut fd, mut paso, mut inicio) = (-1, 0, 0);
        if exportar(pantalla, puntero, &mut fd, &mut paso, &mut inicio) == 0 || fd < 0 {
            return Err("eglExportDMABUFImageMESA".into());
        }
        // SAFETY: el descriptor es nuevo y no tiene otro dueño.
        let archivo = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok((Exportada { formato: formato as u32, modificador, paso: paso as u32, inicio: inicio as u32 }, archivo))
    }

    pub fn lienzo(&self, superficie: &WlSurface, ancho: u32, alto: u32) -> Result<Lienzo, String> {
        let ventana = WlEglSurface::new(superficie.id(), ancho as i32, alto as i32).map_err(|e| e.to_string())?;
        // SAFETY: `ventana` se guarda junto a la superficie y se suelta después de ella.
        let superficie = unsafe {
            self.egl.create_platform_window_surface(self.pantalla, self.config, ventana.ptr() as *mut c_void, &[egl::ATTRIB_NONE])
        }
        .map_err(|e| format!("eglCreatePlatformWindowSurface: {e}"))?;
        self.egl.make_current(self.pantalla, Some(superficie), Some(superficie), Some(self.contexto)).map_err(|e| e.to_string())?;
        // El ritmo lo marcan los avisos de cuadro de Wayland.
        let _ = self.egl.swap_interval(self.pantalla, 0);
        Ok(Lienzo { superficie, ventana, ancho, alto })
    }

    pub fn soltar(&self, lienzo: Lienzo) {
        self.suelto();
        let _ = self.egl.destroy_surface(self.pantalla, lienzo.superficie);
    }

    pub fn dibujar(&self, l: &Lienzo, previo: glow::Texture, nuevo: glow::Texture, paso: Paso, avance: f32) -> Result<(), String> {
        self.egl
            .make_current(self.pantalla, Some(l.superficie), Some(l.superficie), Some(self.contexto))
            .map_err(|e| format!("eglMakeCurrent: {e}"))?;
        let gl = &self.gl;
        // SAFETY: contexto activo.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.viewport(0, 0, l.ancho as i32, l.alto as i32);
            for que in [glow::BLEND, glow::SCISSOR_TEST, glow::DEPTH_TEST, glow::CULL_FACE, glow::STENCIL_TEST] {
                gl.disable(que);
            }
            gl.color_mask(true, true, true, true);
            gl.use_program(Some(self.programa));
            gl.bind_vertex_array(Some(self.vacio));
            let donde = |n: &str| gl.get_uniform_location(self.programa, n);
            for (unidad, (nombre, textura)) in [("previo", previo), ("nuevo", nuevo)].into_iter().enumerate() {
                gl.active_texture(glow::TEXTURE0 + unidad as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(textura));
                gl.uniform_1_i32(donde(nombre).as_ref(), unidad as i32);
            }
            gl.uniform_1_f32(donde("avance").as_ref(), avance);
            gl.uniform_1_f32(donde("aspecto").as_ref(), l.ancho as f32 / l.alto as f32);
            gl.uniform_1_i32(donde("paso").as_ref(), paso as i32);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
        }
        self.egl.swap_buffers(self.pantalla, l.superficie).map_err(|e| format!("eglSwapBuffers: {e}"))
    }

    pub fn textura(&self, pixeles: &[u8], ancho: u32, alto: u32) -> Textura {
        assert_eq!(pixeles.len(), ancho as usize * alto as usize * 4);
        let gl = &self.gl;
        // SAFETY: contexto activo y medidas comprobadas.
        let id = unsafe {
            let t = gl.create_texture().expect("glGenTextures");
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            for (que, valor) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, que, valor as i32);
            }
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            let datos = glow::PixelUnpackData::Slice(Some(pixeles));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, ancho as i32, alto as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, datos);
            gl.bind_texture(glow::TEXTURE_2D, None);
            t
        };
        Textura { gl: self.gl.clone(), id }
    }
}

pub struct Textura {
    gl: Arc<glow::Context>,
    pub id: glow::Texture,
}

impl Drop for Textura {
    fn drop(&mut self) {
        // SAFETY: todo ocurre en el hilo de OpenGL, que siempre tiene el contexto activo.
        unsafe { self.gl.delete_texture(self.id) }
    }
}

impl Lienzo {
    pub fn medir(&mut self, ancho: u32, alto: u32) {
        (self.ancho, self.alto) = (ancho, alto);
        self.ventana.resize(ancho as i32, alto as i32, 0, 0);
    }
}

/// # Safety
/// El contexto tiene que estar activo.
unsafe fn programa(gl: &glow::Context) -> Result<glow::Program, String> {
    unsafe {
        let programa = gl.create_program()?;
        for (tipo, codigo) in [(glow::VERTEX_SHADER, VERTICES), (glow::FRAGMENT_SHADER, PIXELES)] {
            let s = gl.create_shader(tipo)?;
            gl.shader_source(s, codigo);
            gl.compile_shader(s);
            if !gl.get_shader_compile_status(s) {
                return Err(gl.get_shader_info_log(s));
            }
            gl.attach_shader(programa, s);
        }
        gl.link_program(programa);
        if gl.get_program_link_status(programa) { Ok(programa) } else { Err(gl.get_program_info_log(programa)) }
    }
}
