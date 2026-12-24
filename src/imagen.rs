//! Imágenes a la medida del monitor, y el primer cuadro guardado de cada vídeo.

use image::RgbaImage;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::imageops;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const GUARDADOS: usize = 60;

/// Lo que no es una imagen fija se le da a mpv (también los GIF).
pub fn es_video(ruta: &Path) -> bool {
    let e = ruta.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    !matches!(e.as_str(), "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "webp" | "bmp")
}

/// Cubre toda la medida, recortando lo que sobre.
pub fn abrir(ruta: &Path, ancho: u32, alto: u32) -> Result<RgbaImage, String> {
    let mut lector = image::ImageReader::open(ruta)
        .and_then(|l| l.with_guessed_format())
        .map_err(|e| format!("{}: {e}", ruta.display()))?;
    lector.no_limits();
    let mut original = {
        use image::ImageDecoder;
        let mut d = lector.into_decoder().map_err(|e| format!("{}: {e}", ruta.display()))?;
        let giro = d.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut i = image::DynamicImage::from_decoder(d).map_err(|e| format!("{}: {e}", ruta.display()))?;
        i.apply_orientation(giro);
        i
    };
    if (original.width(), original.height()) != (ancho, alto) {
        original = original.resize_to_fill(ancho, alto, imageops::FilterType::Lanczos3);
    }
    Ok(original.into_rgba8())
}

fn carpeta() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/papples")
}

/// Dónde se guarda el primer cuadro de un vídeo. Cambia si cambia el vídeo.
pub fn archivo(video: &Path, ancho: u32, alto: u32) -> Option<PathBuf> {
    let datos = std::fs::metadata(video).ok()?;
    let fecha = datos.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    let huella = sha1_smol::Sha1::from(format!("1|{}|{fecha}|{}", video.display(), datos.len())).digest().to_string();
    Some(carpeta().join(format!("{}-{ancho}x{alto}.png", &huella[..16])))
}

pub fn primer_cuadro(archivo: &Path, ancho: u32, alto: u32) -> Option<RgbaImage> {
    let i = image::open(archivo).ok()?.into_rgba8();
    (i.dimensions() == (ancho, alto)).then_some(i)
}

pub fn guardar_cuadro(video: &Path, ancho: u32, alto: u32, pixeles: Vec<u8>) {
    let guardar = || -> Option<()> {
        let destino = archivo(video, ancho, alto)?;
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
        eprintln!("papples: no se pudo guardar el primer cuadro de {}", video.display());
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
