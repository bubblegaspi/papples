//! Los mensajes, en español o en inglés según el idioma del sistema. No hay nada que elegir: se mira lo mismo que
//! miran los demás programas (LANGUAGE, LC_ALL, LC_MESSAGES y LANG) y, si no hay nada puesto, `/etc/locale.conf`.

use std::sync::OnceLock;

/// El texto que toca. Cualquier idioma que no sea español lee inglés.
pub fn t(espanol: &'static str, ingles: &'static str) -> &'static str {
    static ESPANOL: OnceLock<bool> = OnceLock::new();
    let del_sistema = || std::fs::read_to_string("/etc/locale.conf").unwrap_or_default();
    if *ESPANOL.get_or_init(|| es_espanol(|v| std::env::var(v).ok(), del_sistema)) { espanol } else { ingles }
}

fn es_espanol(variable: impl Fn(&str) -> Option<String>, del_sistema: impl Fn() -> String) -> bool {
    const CUALES: [&str; 3] = ["LC_ALL", "LC_MESSAGES", "LANG"];
    let puesto = CUALES.iter().find_map(|v| variable(v).filter(|x| !x.is_empty())).or_else(|| {
        let archivo = del_sistema();
        CUALES.iter().find_map(|v| {
            let valor = archivo.lines().find_map(|l| l.trim().strip_prefix(v)?.strip_prefix('='))?.trim().trim_matches(['"', '\'']);
            (!valor.is_empty()).then(|| valor.to_owned())
        })
    });
    let Some(puesto) = puesto else { return false };
    if matches!(puesto.split('.').next(), Some("C" | "POSIX")) {
        return false;
    }
    // LANGUAGE es una lista por orden de preferencia: manda el primero que se sepa hablar.
    let lista = variable("LANGUAGE").unwrap_or_default();
    lista.split(':').chain([puesto.as_str()]).find_map(|l| match l.split(['_', '.', '@']).next() {
        Some("es") => Some(true),
        Some("en") => Some(false),
        _ => None,
    }) == Some(true)
}

#[cfg(test)]
mod pruebas {
    fn con(v: &[(&str, &str)], archivo: &str) -> bool {
        super::es_espanol(|n| v.iter().find(|(m, _)| *m == n).map(|(_, x)| x.to_string()), || archivo.into())
    }

    #[test]
    fn manda_el_idioma_del_sistema() {
        assert!(con(&[("LANG", "es_ES.UTF-8")], ""));
        assert!(con(&[("LANG", "es_MX")], ""));
        assert!(!con(&[("LANG", "en_US.UTF-8")], "LANG=es_ES.UTF-8"));
        assert!(!con(&[("LANG", "fr_FR.UTF-8")], ""));
        assert!(!con(&[("LANG", "es_ES.UTF-8"), ("LC_ALL", "C.UTF-8")], ""));
        assert!(con(&[("LANG", "en_US.UTF-8"), ("LC_MESSAGES", "es_ES.UTF-8")], ""));
        assert!(con(&[("LANG", "en_US.UTF-8"), ("LANGUAGE", "ca:es:en")], ""));
        assert!(!con(&[("LANG", "es_ES.UTF-8"), ("LANGUAGE", "en:es")], ""));
    }

    #[test]
    fn sin_variables_vale_el_archivo_del_sistema() {
        assert!(con(&[], "# nota\nLANG=\"es_AR.UTF-8\"\n"));
        assert!(con(&[("LANG", "")], "LC_MESSAGES=es_ES.UTF-8\nLANG=en_US.UTF-8\n"));
        assert!(!con(&[], ""));
    }
}
