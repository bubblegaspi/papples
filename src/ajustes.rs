//! Lo que se puede activar aparte (`papples config`), en `~/.config/papples/config`. Todo empieza apagado.

use crate::idioma::t;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ajustes {
    /// Desenfoque con ventanas abiertas, de 0 a 100.
    pub desenfoque: u32,
    /// Cuánto se oscurece con ventanas abiertas, de 0 a 100.
    pub sombra: u32,
    /// Cuánto se desliza al cambiar de escritorio, en porcentaje del ancho.
    pub deslizar: u32,
    /// `grow`, `outer`, `ripple`, `ink`, `hex` y `clock` salen de donde está el cursor, y no del centro.
    pub desde_cursor: bool,
}

pub const NOMBRES: [&str; 4] = ["blur", "dim", "parallax", "grow-from"];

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
        match nombre {
            "blur" => self.desenfoque = hasta(100)?,
            "dim" => self.sombra = hasta(100)?,
            "parallax" => self.deslizar = hasta(20)?,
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
            "grow-from" => if self.desde_cursor { "cursor" } else { "center" }.into(),
            _ => return None,
        })
    }

    pub fn explica(nombre: &str) -> &'static str {
        match nombre {
            "blur" => t("desenfoque con ventanas abiertas, de 0 a 100", "blur while there are open windows, 0 to 100"),
            "dim" => t("cuánto se oscurece con ventanas abiertas, de 0 a 100", "how much it darkens while there are open windows, 0 to 100"),
            "parallax" => t(
                "cuánto se desliza al cambiar de escritorio, de 0 a 20 (% del ancho)",
                "how far it slides when the workspace changes, 0 to 20 (% of the width)",
            ),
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
        for (n, v) in [("blur", "40"), ("dim", "15%"), ("parallax", "6"), ("grow-from", "cursor")] {
            a.poner(n, v).unwrap();
        }
        assert_eq!(a, Ajustes { desenfoque: 40, sombra: 15, deslizar: 6, desde_cursor: true });
        assert_eq!(NOMBRES.map(|n| a.valor(n).unwrap()), ["40", "15", "6", "cursor"]);
    }

    #[test]
    fn un_valor_malo_no_cambia_nada() {
        let mut a = Ajustes::default();
        for (n, v) in [("blur", "101"), ("dim", "-1"), ("parallax", "50"), ("grow-from", "arriba"), ("nada", "1")] {
            assert!(a.poner(n, v).is_err(), "{n}");
        }
        assert_eq!(a, Ajustes::default());
    }
}
