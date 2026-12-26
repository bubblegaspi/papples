# papples

Fondos de pantalla con imágenes y vídeos para Wayland, con transiciones entre unos y otros.

*Image and video wallpapers for Wayland (wlr-layer-shell), written in Rust.*

![Transición entre dos fondos](docs/transicion.jpg)

- **Un solo proceso** para todos los monitores, con imágenes y vídeos mezclados.
- **Rápido:** un vídeo ya visto aparece en unos 40 ms. Se muestra su primer cuadro guardado y mpv sigue desde ahí.
- **Transiciones** entre cualquier combinación de imagen y vídeo, en todos los monitores a la vez.
- **Ligero:** los vídeos se decodifican en la tarjeta gráfica (nvdec o vaapi) y se pausan cuando no se ven: pantalla
  bloqueada, ventana en pantalla completa o monitor apagado. El mismo vídeo en dos monitores iguales se decodifica una vez.
- **Pase de fondos y efectos** opcionales: desenfoque y sombra con ventanas abiertas, y movimiento al cambiar de escritorio.
- **Resistente:** si se cae, vuelve solo con los mismos fondos; un monitor que se vuelve a conectar recupera el suyo.

## Instalar

Hace falta un compositor con `wlr-layer-shell` (Hyprland, Sway, niri…), OpenGL ES 3, Rust y `mpv` (por libmpv).
Detectar el bloqueo y la pantalla completa solo funciona en Hyprland. Está probado en Hyprland con NVIDIA.

```sh
cargo build --release
install -Dm755 target/release/papples ~/.local/bin/papples
```

Al actualizar, `papples quit` cierra el proceso anterior; el siguiente `papples set` inicia el nuevo.

## Usar

```sh
papples set foto.jpg                                        # en todos los monitores; inicia el proceso si hace falta
papples set eDP-1 foto.jpg HDMI-A-1 video.mp4               # uno distinto en cada monitor
papples set otra.png --transition wipe --duration 1.5       # con otra transición, en segundos
papples set alta.jpg --focus top                            # al recortar, se queda la parte de arriba (o `--focus 30,10`)
papples slideshow ~/Fondos --every 30m --random             # pase de fondos; `papples next` pasa al siguiente
papples slideshow ~/Fondos --keep                            # igual, pero deja el que se ve hasta el primer cambio
papples slideshow stop                                      # lo termina, y se queda el que se ve
papples test                                                # repite la transición con el fondo actual
papples pause                                               # detiene los vídeos; `papples resume` los continúa
papples status                                              # qué se ve en cada monitor, en JSON
papples quit
```

Transiciones: `none`, `fade`, `grow`, `outer`, `wipe`, `wave`, `left`, `slide`, `zoom`, `ripple`, `ink`, `hex`, `blinds`,
`pixelate`, `dissolve`, `clock` y `random`. Si se cambia de fondo a media transición, la que iba sigue hasta acabar y la nueva
empieza encima.

Un monitor que se conecta sin tener nada pedido toma el fondo de `all` o, si no hay, el de otro. Los nombres de los monitores
salen en `papples status`.

Si un archivo no se puede abrir, `papples set` avisa y se queda el fondo que había; el motivo sale también en `papples status`.

Para tener un fondo al entrar basta con que el compositor ejecute `papples set …` al empezar.

## Efectos

Todos vienen apagados. Se cambian con `papples config <opción> <valor>`, se aplican al momento y se guardan en
`~/.config/papples/config`.

| Opción | Valores | Qué hace |
|---|---|---|
| `blur` | 0 a 100 | desenfoca el fondo mientras haya ventanas abiertas en ese monitor |
| `dim` | 0 a 100 | lo oscurece mientras haya ventanas abiertas |
| `parallax` | 0 a 20 | lo desliza al cambiar de escritorio, en porcentaje del monitor |
| `parallax-direction` | `horizontal`, `vertical` | hacia dónde lo desliza |
| `parallax-duration` | 0.2 a 3 | cuántos segundos tarda en llegar (0.8) |
| `cursor-parallax` | 0 a 20 | lo mueve al contrario que el cursor, en porcentaje del monitor |
| `cursor-delay` | 0 a 1 | cuántos segundos espera antes de seguirlo (0) |
| `cursor-duration` | 0.1 a 3 | cuántos segundos tarda en alcanzarlo (0.4): con pocos va pegado, con muchos flota |
| `grow-from` | `center`, `cursor` | de dónde salen `grow`, `outer`, `ripple`, `ink`, `hex` y `clock` |

El recorrido de `parallax` se reparte entre los escritorios que la configuración de Hyprland pone en cada monitor
(`workspace_rule` con `monitor`) o, si no pone ninguno, entre diez.

Para seguir al cursor, el fondo se dibuja en cada cuadro mientras se mueve; quieto, a pantalla completa o con la sesión
bloqueada no se dibuja nada. Los dos movimientos se pueden usar a la vez.

Todos necesitan Hyprland; en otro compositor no hacen nada.

## Idioma

Los mensajes salen en español o en inglés según el idioma del sistema (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG` o
`/etc/locale.conf`). Las órdenes son las mismas en todos.

## Código

| Archivo | Qué hace |
|---|---|
| `src/video.rs` | un vídeo de libmpv en su propio hilo, que entrega texturas a quien dibuja |
| `src/demonio.rs` | superficies, órdenes, transiciones y pausas |
| `src/gl.rs` | EGL y el sombreador de las transiciones |
| `src/imagen.rs` | imágenes y primeros cuadros, guardados en `~/.cache/papples` |
| `src/hypr.rs` | lo que cuenta Hyprland: bloqueo, ventanas, escritorios y cursor |
| `src/pase.rs` | el pase de fondos |
| `src/ajustes.rs`, `src/idioma.rs` | los efectos opcionales, y los mensajes en español e inglés |
| `src/orden.rs` | el socket por el que `papples` habla con el proceso que dibuja |
| `src/cuadros.rs` | decodifica un vídeo para otro programa y le pasa los cuadros por la memoria de la tarjeta (dmabuf) |

## Relacionados

- [lockles](https://github.com/bubblegaspi/lockles): pantalla de bloqueo. Usa papples para los fondos animados.
- [loggles](https://github.com/bubblegaspi/loggles): pantalla de inicio de sesión con el mismo aspecto.

## Licencia

[MIT](LICENSE)
