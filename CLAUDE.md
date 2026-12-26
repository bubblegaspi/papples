# papples

Fondos de pantalla para Wayland, en Rust. Qué hace cada archivo está en la tabla «Código» del README.

## Commits y push

- Un commit por cada cambio, sin esperar a que se pida. Si una tarea trae varios cambios independientes, van en commits
  separados.
- Antes de cada commit tienen que pasar las comprobaciones de abajo.
- Se trabaja directamente en `master`, que es la rama principal: sin ramas ni pull requests salvo que se pidan.
- Cuando la tarea está terminada y comprobada, push a `origin master` sin preguntar, salvo que se haya dicho lo contrario.
  Si algo falla, está a medias o no se ha podido comprobar, no se hace push: se explica qué falta.
- Nunca `push --force` ni reescribir commits ya subidos sin que se pida.
- Los mensajes van en inglés, en imperativo y contando qué cambia para quien lo usa («Add --keep to slideshows, to leave
  the current wallpaper until the first change»). El cuerpo, solo si hace falta explicar algo más.

## Comprobar

```sh
cargo clippy --release --all-targets   # sin avisos
cargo test --release
```

- No pasar `cargo fmt`: el código no sigue su formato y cambiaría casi todos los archivos. Se imita el estilo de alrededor.
- Las pruebas no cubren lo que se dibuja. Si el cambio afecta a lo que se ve, hay que probarlo en marcha o decir
  claramente que falta probarlo.
- Instalar en `~/.local/bin` o cerrar el papples que está en uso (`papples quit`) solo si se pide: es el fondo del
  escritorio.

## Código

- Nombres, comentarios y pruebas en español. Las órdenes, opciones y valores de la línea de comandos, en inglés.
- Todo mensaje que lea el usuario pasa por `t("español", "inglés")`, de `src/idioma.rs`.
- Cada `unsafe` nuevo que no sea evidente lleva un comentario `// SAFETY:`.
- Una orden u opción nueva se añade también a la ayuda de `src/main.rs` (en los dos idiomas) y al README, en el mismo commit.
- Los efectos opcionales empiezan apagados.

## Compatibilidad

lockles y loggles, en repositorios aparte, ejecutan `papples --frames` y lockles además usa el socket `papples.sock`. Si
cambia el protocolo de `src/cuadros.rs` o las respuestas de `src/orden.rs`, avisar antes: puede romperlos.
