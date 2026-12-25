//! Pase de fondos: una carpeta de la que se va tomando uno cada cierto tiempo, en orden o al azar.

use crate::imagen;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub struct Pase {
    pub carpeta: PathBuf,
    pub cada: Duration,
    pub azar: bool,
    /// La transición, con el nombre que se pidió: `random` cambia cada vez.
    pub paso: String,
    pub dura: f32,
    pub proximo: Instant,
    /// El que tiene ahora cada monitor.
    pub puestos: BTreeMap<String, PathBuf>,
    /// Los que quedan de esta vuelta, el siguiente al final.
    quedan: Vec<PathBuf>,
    semilla: u64,
}

impl Pase {
    pub fn nuevo(carpeta: PathBuf, cada: Duration, azar: bool) -> Self {
        let semilla = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1;
        Self { carpeta, cada, azar, paso: "grow".into(), dura: 1.3, proximo: Instant::now() + cada, puestos: BTreeMap::new(), quedan: Vec::new(), semilla }
    }

    fn sortear(&mut self, entre: usize) -> usize {
        // xorshift64
        self.semilla ^= self.semilla << 13;
        self.semilla ^= self.semilla >> 7;
        self.semilla ^= self.semilla << 17;
        (self.semilla % entre as u64) as usize
    }

    /// El que toca ahora en ese monitor. La carpeta se vuelve a mirar en cada vuelta.
    pub fn siguiente(&mut self, monitor: &str) -> Option<PathBuf> {
        let anterior = self.puestos.get(monitor).cloned();
        for _ in 0..2 {
            while let Some(r) = self.quedan.pop() {
                if r.is_file() {
                    self.puestos.insert(monitor.to_owned(), r.clone());
                    return Some(r);
                }
            }
            self.quedan = listar(&self.carpeta);
            if self.azar {
                for i in (1..self.quedan.len()).rev() {
                    let j = self.sortear(i + 1);
                    self.quedan.swap(i, j);
                }
                // Que una vuelta nueva no empiece por el que ya se ve.
                if self.quedan.len() > 1 && self.quedan.last() == anterior.as_ref() {
                    self.quedan.rotate_right(1);
                }
            } else {
                self.quedan.reverse();
            }
        }
        None
    }
}

/// Las imágenes y vídeos de una carpeta y de las que tenga dentro, por orden de nombre.
pub fn listar(carpeta: &Path) -> Vec<PathBuf> {
    fn mirar(carpeta: &Path, hondo: u32, salen: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(carpeta).into_iter().flatten().flatten() {
            let ruta = e.path();
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if ruta.is_dir() {
                if hondo < 6 {
                    mirar(&ruta, hondo + 1, salen);
                }
            } else if imagen::sirve(&ruta) {
                salen.push(ruta);
            }
        }
    }
    let mut salen = Vec::new();
    mirar(carpeta, 0, &mut salen);
    salen.sort();
    salen
}

/// `45s`, `30m`, `2h`, o segundos sin más.
pub fn tiempo(texto: &str) -> Option<Duration> {
    let (numero, por) = match texto.strip_suffix(['s', 'm', 'h']) {
        Some(n) => (n, if texto.ends_with('h') { 3600.0 } else if texto.ends_with('m') { 60.0 } else { 1.0 }),
        None => (texto, 1.0),
    };
    let segundos = numero.parse::<f64>().ok()? * por;
    (5.0..=604_800.0).contains(&segundos).then(|| Duration::from_secs_f64(segundos))
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn carpeta(nombre: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("papples-pase-{nombre}-{}", std::process::id()));
        std::fs::create_dir_all(d.join("dentro")).unwrap();
        for a in ["b.png", "a.jpg", "nota.txt", ".oculta.png", "dentro/c.mp4"] {
            std::fs::write(d.join(a), "x").unwrap();
        }
        d
    }

    #[test]
    fn en_orden_y_vuelve_a_empezar() {
        let d = carpeta("orden");
        let mut p = Pase::nuevo(d.clone(), Duration::from_secs(5), false);
        let salen: Vec<_> = (0..4).map(|_| p.siguiente("X").unwrap()).collect();
        assert_eq!(salen, [d.join("a.jpg"), d.join("b.png"), d.join("dentro/c.mp4"), d.join("a.jpg")]);
        std::fs::remove_dir_all(d).unwrap();
        assert!(p.siguiente("X").is_none());
    }

    #[test]
    fn al_azar_salen_todos_y_no_se_repite_el_que_se_ve() {
        let d = carpeta("azar");
        let mut p = Pase::nuevo(d.clone(), Duration::from_secs(5), true);
        let mut antes = PathBuf::new();
        for _ in 0..40 {
            let mut vuelta: Vec<_> = (0..3).map(|_| p.siguiente("X").unwrap()).collect();
            assert_ne!(vuelta[0], antes);
            antes = vuelta[2].clone();
            vuelta.sort();
            vuelta.dedup();
            assert_eq!(vuelta.len(), 3);
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn tiempos() {
        assert_eq!(["45s", "30m", "2h", "90"].map(|x| tiempo(x).unwrap().as_secs()), [45, 1800, 7200, 90]);
        assert!(["", "m", "1s", "-5m", "NaN", "inf", "3d"].iter().all(|x| tiempo(x).is_none()));
    }
}
