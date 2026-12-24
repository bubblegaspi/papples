# telon

Fondos de pantalla con imágenes y vídeos para Wayland (Hyprland y otros con `wlr-layer-shell`). Reemplaza a
awww + mpvpaper con un solo proceso para todos los monitores.

- Un vídeo ya visto aparece en unos 40 ms: se muestra su primer cuadro guardado (`~/.cache/telon`) y mpv sigue desde ahí.
- Transiciones entre imágenes y vídeos, en cualquier combinación, con todos los monitores a la vez.
- Los vídeos se decodifican en la tarjeta gráfica (nvdec, o vaapi) y se pausan cuando no se ven: pantalla bloqueada,
  ventana en pantalla completa, o un monitor que deja de pedir cuadros.
- El mismo vídeo en dos monitores iguales se decodifica una vez.
- Si se cae, vuelve solo con los mismos fondos; un monitor que se conecta recupera el suyo.

## Uso

```sh
telon poner DP-3 foto.jpg DP-1 video.mp4 --paso wipe --dura 1.5   # inicia el proceso si hace falta
telon probar            # repite la transición
telon estado            # JSON
telon pausar            # y `telon seguir`
telon salir
```

Transiciones: `none`, `fade`, `grow`, `outer`, `wipe`, `wave`, `left`, `random`.

`~/.config/quickshell/bin/theme` lo usa solo si está instalado; sin él vuelve a awww, hyprpaper y mpvpaper.

## Compilar

Necesita `mpv` (libmpv).

```sh
cargo build --release && install -m755 target/release/telon ~/.local/bin/telon
telon salir   # el que esté funcionando es el anterior; `theme restore` lo inicia de nuevo
```

## Código

- `src/video.rs` (biblioteca): un vídeo de libmpv en su propio hilo, que entrega texturas a quien dibuja.
- `src/demonio.rs`: superficies, órdenes, transiciones y pausas. `src/gl.rs`: EGL y el sombreador.
- `src/cuadros.rs`: decodifica un vídeo para otro programa y le pasa los cuadros por la memoria de la tarjeta
  (dmabuf). Lo usa candado, que así no carga mpv.
- `src/imagen.rs`: imágenes y primeros cuadros. `src/hypr.rs`: bloqueo y pantalla completa. `src/orden.rs`: el socket.
