//! Lo que se puede activar aparte (`papples config`), en `~/.config/papples/config`. Todo empieza apagado.

use crate::idioma::t;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Ajustes {
    /// Desenfoque con ventanas abiertas, de 0 a 100.
    pub desenfoque: u32,
    /// Cuánto se oscurece con ventanas abiertas, de 0 a 100.
    pub sombra: u32,
    /// Cuánto se desliza al cambiar de escritorio, en porcentaje del ancho, o del alto si va en vertical.
    pub deslizar: u32,
    pub en_vertical: bool,
    /// Los segundos que tarda en llegar.
    pub dura_deslizar: f32,
    /// Cuánto se mueve al contrario que el cursor, en porcentaje del monitor.
    pub raton: u32,
    /// Los segundos que espera antes de seguirlo, y los que tarda en alcanzarlo.
    pub espera_raton: f32,
    pub dura_raton: f32,
    /// `grow`, `outer`, `ripple`, `ink`, `hex` y `clock` salen de donde está el cursor, y no del centro.
    pub desde_cursor: bool,
}

impl Default for Ajustes {
    fn default() -> Self {
        Self { desenfoque: 0, sombra: 0, deslizar: 0, en_vertical: false, dura_deslizar: 0.8, raton: 0, espera_raton: 0.0, dura_raton: 0.4, desde_cursor: false }
    }
}

pub const NOMBRES: [&str; 9] = [
    "blur",
    "dim",
    "parallax",
    "parallax-direction",
    "parallax-duration",
    "cursor-parallax",
    "cursor-delay",
    "cursor-duration",
    "grow-from",
];

fn archivo() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()).map(PathBuf::from);
    Some(base.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?.join("papples/config"))
}

impl Ajustes {
    pub fn leer() -> Self {
        let texto = archivo().and_then(|a| std::fs::read_to_string(a).ok()).unwrap_or_default();
        let mut a = Self::default();
        for (nombre, valor) in texto.lines().filter(|l| !l.trim_start().starts_with('#')).filter_map(|l| l.split_once('=')) {
            if let Err(e) = a.poner(nombre.trim(), valor.trim()) {
                eprintln!("papples: config: {e}");
            }
        }
        a
    }

    pub fn poner(&mut self, nombre: &str, valor: &str) -> Result<(), String> {
        let hasta = |tope: u32| match valor.trim_end_matches('%').parse::<u32>() {
            Ok(n) if n <= tope => Ok(n),
            _ => Err(format!("{nombre}: {} {tope}", t("tiene que ser un número entre 0 y", "must be a number between 0 and"))),
        };
        let segundos = |de: f32, a: f32| match valor.parse::<f32>() {
            Ok(n) if (de..=a).contains(&n) => Ok(n),
            _ => Err(format!("{nombre}: {} {de} {} {a}", t("tiene que ser un número entre", "must be a number between"), t("y", "and"))),
        };
        match nombre {
            "blur" => self.desenfoque = hasta(100)?,
            "dim" => self.sombra = hasta(100)?,
            "parallax" => self.deslizar = hasta(20)?,
            "parallax-direction" => {
                self.en_vertical = match valor {
                    "vertical" => true,
                    "horizontal" => false,
                    _ => return Err(format!("{nombre}: {}", t("tiene que ser horizontal o vertical", "must be horizontal or vertical"))),
                }
            }
            "parallax-duration" => self.dura_deslizar = segundos(0.2, 3.0)?,
            "cursor-parallax" => self.raton = hasta(20)?,
            "cursor-delay" => self.espera_raton = segundos(0.0, 1.0)?,
            "cursor-duration" => self.dura_raton = segundos(0.1, 3.0)?,
            "grow-from" => {
                self.desde_cursor = match valor {
                    "cursor" => true,
                    "center" => false,
                    _ => return Err(format!("grow-from: {}", t("tiene que ser center o cursor", "must be center or cursor"))),
                }
            }
            _ => return Err(format!("{}: {nombre}", t("opción desconocida", "unknown option"))),
        }
        Ok(())
    }

    pub fn valor(&self, nombre: &str) -> Option<String> {
        Some(match nombre {
            "blur" => self.desenfoque.to_string(),
            "dim" => self.sombra.to_string(),
            "parallax" => self.deslizar.to_string(),
            "parallax-direction" => if self.en_vertical { "vertical" } else { "horizontal" }.into(),
            "parallax-duration" => self.dura_deslizar.to_string(),
            "cursor-parallax" => self.raton.to_string(),
            "cursor-delay" => self.espera_raton.to_string(),
            "cursor-duration" => self.dura_raton.to_string(),
            "grow-from" => if self.desde_cursor { "cursor" } else { "center" }.into(),
            _ => return None,
        })
    }

    pub fn explica(nombre: &str) -> &'static str {
        match nombre {
            "blur" => t("desenfoque con ventanas abiertas, de 0 a 100", "blur while there are open windows, 0 to 100"),
            "dim" => t("cuánto se oscurece con ventanas abiertas, de 0 a 100", "how much it darkens while there are open windows, 0 to 100"),
            "parallax" => t(
                "cuánto se desliza al cambiar de escritorio, de 0 a 20 (% del monitor)",
                "how far it slides when the workspace changes, 0 to 20 (% of the monitor)",
            ),
            "parallax-direction" => t("hacia dónde se desliza: horizontal o vertical", "which way it slides: horizontal or vertical"),
            "parallax-duration" => t("cuánto tarda en deslizarse, de 0.2 a 3 segundos", "how long it takes to slide, 0.2 to 3 seconds"),
            "cursor-parallax" => t(
                "cuánto se mueve al contrario que el cursor, de 0 a 20 (% del monitor)",
                "how far it moves away from the cursor, 0 to 20 (% of the monitor)",
            ),
            "cursor-delay" => t("cuánto espera antes de seguir al cursor, de 0 a 1 segundos", "how long it waits before following the cursor, 0 to 1 seconds"),
            "cursor-duration" => t("cuánto tarda en alcanzar al cursor, de 0.1 a 3 segundos", "how long it takes to catch up with the cursor, 0.1 to 3 seconds"),
            _ => t("de dónde salen grow, outer, ripple, ink, hex y clock: center o cursor", "where grow, outer, ripple, ink, hex and clock start: center or cursor"),
        }
    }

    pub fn guardar(&self) -> Result<(), String> {
        let destino = archivo().ok_or_else(|| t("falta HOME", "HOME is not set").to_owned())?;
        let texto: String =
            NOMBRES.iter().map(|n| format!("# {}\n{n} = {}\n\n", Self::explica(n), self.valor(n).unwrap_or_default())).collect();
        let falla = |e: std::io::Error| format!("{}: {e}", destino.display());
        std::fs::create_dir_all(destino.parent().unwrap_or(&destino)).map_err(falla)?;
        let temporal = destino.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&temporal, texto).and_then(|()| std::fs::rename(&temporal, &destino)).map_err(falla)
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn lo_que_se_pone_se_lee_igual() {
        let mut a = Ajustes::default();
        for (n, v) in [("blur", "40"), ("dim", "15%"), ("parallax", "6"), ("parallax-direction", "vertical"), ("parallax-duration", "1.2"), ("cursor-parallax", "3"), ("cursor-delay", "0.2"), ("cursor-duration", "0.5"), ("grow-from", "cursor")] {
            a.poner(n, v).unwrap();
        }
        assert_eq!(a, Ajustes { desenfoque: 40, sombra: 15, deslizar: 6, en_vertical: true, dura_deslizar: 1.2, raton: 3, espera_raton: 0.2, dura_raton: 0.5, desde_cursor: true });
        assert_eq!(NOMBRES.map(|n| a.valor(n).unwrap()), ["40", "15", "6", "vertical", "1.2", "3", "0.2", "0.5", "cursor"]);
    }

    #[test]
    fn un_valor_malo_no_cambia_nada() {
        let mut a = Ajustes::default();
        for (n, v) in [("blur", "101"), ("dim", "-1"), ("parallax", "50"), ("parallax-direction", "arriba"), ("parallax-duration", "NaN"), ("cursor-parallax", "21"), ("cursor-delay", "1.1"), ("cursor-duration", "0"), ("grow-from", "arriba"), ("nada", "1")] {
            assert!(a.poner(n, v).is_err(), "{n}");
        }
        assert_eq!(a, Ajustes::default());
    }
}
