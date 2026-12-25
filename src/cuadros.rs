//! `papples --cuadros <ruta> <ancho> <alto> <segundo>`: decodifica un vídeo para otro programa, como lockles.
//!
//! Así ese programa no carga mpv, ni se cae con él. Hablan por el socket que llega como entrada estándar:
//!
//! - Primero va la cabecera (`cabecera`) con tres texturas en forma de dmabuf. Después, un byte por cuadro:
//!   el número de la textura (0 a 2) en la que está. RGBA, y la primera fila es la de arriba.
//! - De vuelta llega el número de cada textura que ya se puede volver a pintar, `p` para pausar y `s` para
//!   seguir. Al cerrarse el socket, este proceso termina.

use crate::gl::{self, Exportada, Gl};
use calloop::generic::Generic;
use calloop::{EventLoop, Interest, Mode, PostAction, ping};
use glow::HasContext;
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
use std::io::{ErrorKind, IoSlice, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use crate::idioma::t;
use papples::video::{Encargo, Video};
use wayland_client::Connection;

const TEXTURAS: usize = 3;

struct Servidor {
    gl: Gl,
    video: Video,
    medida: (u32, u32),
    texturas: [glow::Texture; TEXTURAS],
    /// Para copiar: de dónde y adónde.
    fbos: [glow::Framebuffer; 2],
    libres: Vec<u8>,
    enchufe: UnixStream,
    fin: Option<Result<(), String>>,
}

pub fn servir(ruta: &Path, medida: (u32, u32), desde: f64) -> Result<(), String> {
    // SAFETY: la entrada estándar es de este proceso, y nadie más la usa.
    let enchufe = unsafe { UnixStream::from_raw_fd(0) };
    enchufe.set_nonblocking(true).map_err(|e| format!("{}: {e}", t("la entrada no es un socket", "the input is not a socket")))?;
    let conexion = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let gl = Gl::nuevo(&conexion)?;
    let (texturas, fbos) = preparar(&gl.gl, medida)?;
    let exportadas = texturas.iter().map(|t| gl.exportar(*t)).collect::<Result<Vec<_>, _>>()?;
    {
        let archivos: Vec<_> = exportadas.iter().map(|e| e.1.as_fd()).collect();
        let mut sitio = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(TEXTURAS))];
        let mut aparte = SendAncillaryBuffer::new(&mut sitio);
        aparte.push(SendAncillaryMessage::ScmRights(&archivos));
        let datos = cabecera(medida, &exportadas.iter().map(|e| &e.0).collect::<Vec<_>>());
        sendmsg(&enchufe, &[IoSlice::new(&datos)], &mut aparte, SendFlags::NOSIGNAL).map_err(|e| format!("sendmsg: {e}"))?;
    }
    let mut eventos: EventLoop<Servidor> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let (ping, avisos) = ping::make_ping().map_err(|e| e.to_string())?;
    let encargo = Encargo {
        ruta: ruta.to_owned(),
        ancho: medida.0,
        alto: medida.1,
        foco: (0.5, 0.5),
        desde,
        buscar: gl::buscar,
        activar: Box::new(gl.compartido()?),
        avisar: Box::new(move || ping.ping()),
        primero: None,
    };
    let video = Video::nuevo(gl.gl.clone(), encargo);
    let ordenes = enchufe.try_clone().map_err(|e| e.to_string())?;
    let mut servidor = Servidor { gl, video, medida, texturas, fbos, libres: (0..TEXTURAS as u8).collect(), enchufe, fin: None };
    let bucle = eventos.handle();
    bucle.insert_source(avisos, |_, _, s: &mut Servidor| s.cuadro()).map_err(|e| e.to_string())?;
    bucle
        .insert_source(Generic::new(ordenes, Interest::READ, Mode::Level), |_, ordenes, s: &mut Servidor| {
            s.obedecer(ordenes);
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.to_string())?;
    loop {
        eventos.dispatch(None, &mut servidor).map_err(|e| e.to_string())?;
        if let Some(fin) = servidor.fin.take() {
            return fin;
        }
    }
}

impl Servidor {
    fn cuadro(&mut self) {
        if let Some(e) = self.video.fallo() {
            self.fin = Some(Err(e));
            return;
        }
        // Sin una textura libre no se pinta: el otro programa va atrasado y ya pedirá.
        if self.libres.is_empty() || !self.video.tomar() {
            return;
        }
        let (Some(origen), Some(n)) = (self.video.textura(), self.libres.pop()) else { return };
        let (ancho, alto) = (self.medida.0 as i32, self.medida.1 as i32);
        let gl = &self.gl.gl;
        // SAFETY: contexto activo en este hilo. Al otro proceso solo le llega el número cuando la tarjeta
        // ya terminó la copia, porque entre procesos no hay otra espera.
        unsafe {
            for (fbo, textura, donde) in [(self.fbos[0], origen, glow::READ_FRAMEBUFFER), (self.fbos[1], self.texturas[n as usize], glow::DRAW_FRAMEBUFFER)] {
                gl.bind_framebuffer(donde, Some(fbo));
                gl.framebuffer_texture_2d(donde, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(textura), 0);
            }
            gl.blit_framebuffer(0, 0, ancho, alto, 0, 0, ancho, alto, glow::COLOR_BUFFER_BIT, glow::NEAREST);
            gl.finish();
        }
        if let Err(e) = self.enchufe.write_all(&[n]) {
            self.fin = Some(Err(format!("{}: {e}", t("no se pudo entregar un cuadro", "could not deliver a frame"))));
        }
    }

    fn obedecer(&mut self, mut ordenes: &UnixStream) {
        let mut datos = [0u8; 64];
        let mut volvio = false;
        loop {
            match ordenes.read(&mut datos) {
                Ok(0) => return self.fin = Some(Ok(())),
                Ok(n) => {
                    for &orden in &datos[..n] {
                        match orden {
                            b'p' => self.video.pausar(true),
                            b's' => self.video.pausar(false),
                            n if (n as usize) < TEXTURAS && !self.libres.contains(&n) => {
                                self.libres.push(n);
                                volvio = true;
                            }
                            _ => {}
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => return self.fin = Some(Ok(())),
            }
        }
        if volvio {
            self.cuadro(); // por si había uno esperando sitio
        }
    }
}

/// 48 bytes, en el orden de la máquina: `TEL1`, ancho, alto, formato, modificador (8) y, por textura, bytes
/// por fila y dónde empieza.
fn cabecera(medida: (u32, u32), texturas: &[&Exportada]) -> Vec<u8> {
    let mut d = b"TEL1".to_vec();
    for n in [medida.0, medida.1, texturas[0].formato] {
        d.extend(n.to_ne_bytes());
    }
    d.extend(texturas[0].modificador.to_ne_bytes());
    for t in texturas {
        d.extend(t.paso.to_ne_bytes());
        d.extend(t.inicio.to_ne_bytes());
    }
    d
}

type Preparadas = ([glow::Texture; TEXTURAS], [glow::Framebuffer; 2]);

fn preparar(gl: &glow::Context, medida: (u32, u32)) -> Result<Preparadas, String> {
    // SAFETY: contexto activo en este hilo.
    unsafe {
        let mut texturas = Vec::new();
        for _ in 0..TEXTURAS {
            let t = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, medida.0 as i32, medida.1 as i32);
            texturas.push(t);
        }
        gl.bind_texture(glow::TEXTURE_2D, None);
        let fbos = [gl.create_framebuffer()?, gl.create_framebuffer()?];
        match gl.get_error() {
            glow::NO_ERROR => Ok((texturas.try_into().map_err(|_| "texturas")?, fbos)),
            e => Err(format!("{} ({e:#x})", t("error de OpenGL al crear las texturas", "OpenGL error creating the textures"))),
        }
    }
}
