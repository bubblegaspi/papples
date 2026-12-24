# papples

Fondos de pantalla con imágenes y vídeos para Wayland, con transiciones entre unos y otros.

*Image and video wallpapers for Wayland (wlr-layer-shell), written in Rust.*

![Transición entre dos fondos](docs/transicion.jpg)

- **Un solo proceso** para todos los monitores, con imágenes y vídeos mezclados.
- **Rápido:** un vídeo ya visto aparece en unos 40 ms. Se muestra su primer cuadro guardado y mpv sigue desde ahí.
- **Transiciones** entre cualquier combinación de imagen y vídeo, en todos los monitores a la vez.
- **Ligero:** los vídeos se decodifican en la tarjeta gráfica (nvdec o vaapi) y se pausan cuando no se ven: pantalla
  bloqueada, ventana en pantalla completa o monitor apagado. El mismo vídeo en dos monitores iguales se decodifica una vez.
- **Resistente:** si se cae, vuelve solo con los mismos fondos; un monitor que se vuelve a conectar recupera el suyo.

## Instalar

Hace falta un compositor con `wlr-layer-shell` (Hyprland, Sway, niri…), OpenGL ES 3, Rust y `mpv` (por libmpv).
Detectar el bloqueo y la pantalla completa solo funciona en Hyprland. Está probado en Hyprland con NVIDIA.

```sh
cargo build --release
install -Dm755 target/release/papples ~/.local/bin/papples
```

Al actualizar, `papples salir` cierra el proceso anterior; el siguiente `papples poner` inicia el nuevo.

## Usar

```sh
papples poner DP-3 foto.jpg DP-1 video.mp4                  # inicia el proceso si hace falta
papples poner DP-3 otra.png --paso wipe --dura 1.5          # con otra transición, en segundos
papples probar                                              # repite la transición con el fondo actual
papples pausar                                              # detiene los vídeos; `papples seguir` los continúa
papples estado                                              # qué se ve en cada monitor, en JSON
papples salir
```

Transiciones: `none`, `fade`, `grow`, `outer`, `wipe`, `wave`, `left` y `random`.

Para tener un fondo al entrar basta con que el compositor ejecute `papples poner …` al empezar.

## Código

| Archivo | Qué hace |
|---|---|
| `src/video.rs` | un vídeo de libmpv en su propio hilo, que entrega texturas a quien dibuja |
| `src/demonio.rs` | superficies, órdenes, transiciones y pausas |
| `src/gl.rs` | EGL y el sombreador de las transiciones |
| `src/imagen.rs` | imágenes y primeros cuadros, guardados en `~/.cache/papples` |
| `src/hypr.rs` | bloqueo y pantalla completa en Hyprland |
| `src/orden.rs` | el socket por el que `papples` habla con el proceso que dibuja |
| `src/cuadros.rs` | decodifica un vídeo para otro programa y le pasa los cuadros por la memoria de la tarjeta (dmabuf) |

## Relacionados

- [lockles](https://github.com/bubblegaspi/lockles): pantalla de bloqueo. Usa papples para los fondos animados.
- [loggles](https://github.com/bubblegaspi/loggles): pantalla de inicio de sesión con el mismo aspecto.

## Licencia

[MIT](LICENSE)
