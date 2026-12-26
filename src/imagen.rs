//! Imágenes a la medida del monitor, y el primer cuadro guardado de cada vídeo.

use crate::idioma::t;
use image::RgbaImage;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::imageops;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::UNIX_EPOCH;

const GUARDADOS: usize = 60;

/// Lo que no es una imagen fija se le da a mpv (también los GIF).
pub fn es_video(ruta: &Path) -> bool {
    let e = ruta.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    !matches!(e.as_str(), "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "webp" | "bmp")
}

/// Lo que se toma de una carpeta, donde puede haber cualquier cosa.
pub fn sirve(ruta: &Path) -> bool {
    let e = ruta.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    !es_video(ruta) || matches!(e.as_str(), "mp4" | "webm" | "mkv" | "mov" | "m4v" | "avi" | "gif" | "avif" | "jxl")
}

/// Qué parte de la imagen se queda: el hueco más grande con la forma pedida, arrimado al punto `foco` (de 0 a 1).
fn recorte((w, h): (u32, u32), (ancho, alto): (u32, u32), foco: (f32, f32)) -> (u32, u32, u32, u32) {
    let (w, h, ancho, alto) = (w as f64, h as f64, ancho as f64, alto as f64);
    let k = (w / ancho).min(h / alto);
    let (rw, rh) = ((ancho * k).round().clamp(1.0, w), (alto * k).round().clamp(1.0, h));
    let sitio = |libre: f64, f: f32| (libre * f.clamp(0.0, 1.0) as f64).round() as u32;
    (sitio(w - rw, foco.0), sitio(h - rh, foco.1), rw as u32, rh as u32)
}

/// Abrir una imagen grande llega a ocupar cientos de megas: solo se abren dos a la vez, y las demás esperan.
static LIBRES: (Mutex<u32>, Condvar) = (Mutex::new(2), Condvar::new());

struct Turno;

impl Turno {
    fn esperar() -> Self {
        let libres = LIBRES.0.lock().unwrap_or_else(|e| e.into_inner());
        *LIBRES.1.wait_while(libres, |n| *n == 0).unwrap_or_else(|e| e.into_inner()) -= 1;
        Self
    }
}

impl Drop for Turno {
    fn drop(&mut self) {
        *LIBRES.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        LIBRES.1.notify_one();
    }
}

/// Como `abrir`, cuando le toque. Nada si para entonces ya no hace falta.
pub fn abrir_por_turno(ruta: &Path, ancho: u32, alto: u32, foco: (f32, f32), hace_falta: impl Fn() -> bool) -> Option<Result<RgbaImage, String>> {
    let _turno = Turno::esperar();
    hace_falta().then(|| abrir(ruta, ancho, alto, foco))
}

/// Cubre toda la medida, recortando lo que sobre.
pub fn abrir(ruta: &Path, ancho: u32, alto: u32, foco: (f32, f32)) -> Result<RgbaImage, String> {
    let mut lector = image::ImageReader::open(ruta)
        .and_then(|l| l.with_guessed_format())
        .map_err(|e| e.to_string())?;
    lector.no_limits();
    let mut original = {
        use image::ImageDecoder;
        let mut d = lector.into_decoder().map_err(|e| e.to_string())?;
        let giro = d.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut i = image::DynamicImage::from_decoder(d).map_err(|e| e.to_string())?;
        i.apply_orientation(giro);
        i
    };
    if (original.width(), original.height()) != (ancho, alto) {
        let (x, y, w, h) = recorte((original.width(), original.height()), (ancho, alto), foco);
        if (w, h) != (original.width(), original.height()) {
            original = original.crop_imm(x, y, w, h);
        }
        if (w, h) != (ancho, alto) {
            original = original.resize_exact(ancho, alto, imageops::FilterType::Lanczos3);
        }
    }
    Ok(original.into_rgba8())
}

fn carpeta() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/papples")
}

/// Dónde se guarda el primer cuadro de un vídeo. Cambia si cambia el vídeo.
pub fn archivo(video: &Path, ancho: u32, alto: u32, foco: (f32, f32)) -> Option<PathBuf> {
    let datos = std::fs::metadata(video).ok()?;
    let fecha = datos.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    let huella = sha1_smol::Sha1::from(format!("1|{}|{fecha}|{}{}", video.display(), datos.len(), if foco == (0.5, 0.5) { String::new() } else { format!("|{foco:?}") })).digest().to_string();
    Some(carpeta().join(format!("{}-{ancho}x{alto}.png", &huella[..16])))
}

pub fn primer_cuadro(archivo: &Path, ancho: u32, alto: u32) -> Option<RgbaImage> {
    let i = image::open(archivo).ok()?.into_rgba8();
    (i.dimensions() == (ancho, alto)).then_some(i)
}

pub fn guardar_cuadro(video: &Path, (ancho, alto): (u32, u32), foco: (f32, f32), pixeles: Vec<u8>) {
    let guardar = || -> Option<()> {
        let destino = archivo(video, ancho, alto, foco)?;
        std::fs::create_dir_all(carpeta()).ok()?;
        let rgb = image::DynamicImage::ImageRgba8(RgbaImage::from_raw(ancho, alto, pixeles)?).into_rgb8();
        let temporal = destino.with_extension(format!("tmp{}", std::process::id()));
        let f = std::io::BufWriter::new(std::fs::File::create(&temporal).ok()?);
        rgb.write_with_encoder(PngEncoder::new_with_quality(f, CompressionType::Fast, FilterType::Adaptive)).ok()?;
        std::fs::rename(temporal, destino).ok()?;
        limpiar();
        Some(())
    };
    if guardar().is_none() {
        eprintln!("papples: {} {}", t("no se pudo guardar el primer cuadro de", "could not save the first frame of"), video.display());
    }
}

fn limpiar() {
    let Ok(lista) = std::fs::read_dir(carpeta()) else { return };
    let mut archivos: Vec<_> = lista
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "png"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    archivos.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, ruta) in archivos.into_iter().skip(GUARDADOS) {
        let _ = std::fs::remove_file(ruta);
    }
}

#[cfg(test)]
mod pruebas {
    use super::recorte;

    #[test]
    fn el_recorte_sigue_al_foco_y_nunca_se_sale() {
        assert_eq!(recorte((4000, 1000), (1920, 1080), (0.0, 0.5)), (0, 0, 1778, 1000));
        assert_eq!(recorte((4000, 1000), (1920, 1080), (1.0, 0.5)), (2222, 0, 1778, 1000));
        assert_eq!(recorte((1000, 3000), (1000, 1000), (0.5, 0.0)), (0, 0, 1000, 1000));
        for (w, h) in [(1, 1), (7, 5000), (1919, 1081), (3840, 2160)] {
            for (a, b) in [(1920, 1080), (1080, 1920), (3440, 1440)] {
                let (x, y, rw, rh) = recorte((w, h), (a, b), (1.0, 1.0));
                assert!(x + rw <= w && y + rh <= h && rw > 0 && rh > 0);
            }
        }
    }
}
