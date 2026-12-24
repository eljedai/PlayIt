# PlayNow

Reproductor multimedia para **Linux** escrito en **Rust** con UI en **GPUI** y
motor de reproducción vía **libmpv**. Reproduce prácticamente cualquier
archivo o stream, con selección de pistas, captura, avance frame a frame,
zoom, relación de aspecto, YouTube y torrents.

## Características

- **Cualquier formato**: todo lo que soporte mpv/ffmpeg (Matroska, MP4, AVI,
  WebM, Ogg, MP3, FLAC, …) más streams HTTP/HTTPS y URLs.
- **Pistas**: selección de pista de video, audio y subtítulos (incluidos
  externos), con opción de desactivar audio/subtítulos.
- **Captura (snapshot)**: guarda el frame actual como PNG en
  `~/Pictures/PlayNow`.
- **Frame a frame**: avance/retroceso cuadro a cuadro (pausa automática).
- **Zoom por pasos** y **paneo**, más **ciclo de relación de aspecto**
  (auto, 16:9, 4:3, 1:1, 16:10, 2.35:1).
- **Velocidad de reproducción** (0.1x pasos, reset a 1x).
- **YouTube**: resuelve el stream sin `yt-dlp` (API InnerTube vía
  `innertube-rs`): vídeo y audio llegan como flujos separados y mpv los
  reproduce sincronizados. `yt-dlp` queda como respaldo opcional.
- **Torrents**: streaming desde enlaces *magnet*, archivos `.torrent` o URLs,
  usando `librqbit` servido por un servidor HTTP local con soporte `Range`.
- **Barra de controles translúcida** con seek bar arrastrable, que se
  auto-oculta: botones circulares centrados (−10 s, play/pausa, +10 s),
  tiempo a la izquierda y, a la derecha, silenciar, **slider de volumen**
  arrastrable y botón de menú.
- **Menú contextual** (clic derecho, botón `⋮` o `Shift+F10`) con el resto
  de las opciones: abrir archivo, URL/torrent, pegar, pistas, aspecto, zoom,
  estadísticas, ayuda y salir.
- **Ctrl+V** pega del portapapeles y abre la URL/magnet/ruta; también se
  puede **arrastrar y soltar** un archivo sobre la ventana para abrirlo, y la
  **rueda del ratón** ajusta el volumen.
- **Overlays**: pistas, ayuda (atajos), estadísticas, abrir URL y menú
  contextual.
- **Abrir archivo** usa el explorador **nativo** del escritorio
  (xdg-desktop-portal → kdialog → zenity).
- **Toasts** de estado y título de ventana sincronizado con el medio.

## Atajos de teclado

| Tecla            | Acción                          |
| ---------------- | ------------------------------- |
| `Espacio`        | Reproducir / pausar             |
| `←` / `→`        | Retroceder / avanzar 10 s       |
| `↑` / `↓`        | Volumen ±2%                     |
| `Ctrl+V`         | Pegar y abrir (URL, magnet, ruta) |
| `Clic derecho`   | Menú contextual                 |
| `Shift+F10`      | Menú contextual (teclado)       |
| Rueda            | Volumen ±2.5%                   |
| Arrastrar archivo| Abrir al soltarlo               |
| `M`              | Silenciar                       |
| `F`              | Pantalla completa               |
| `S`              | Captura (PNG)                   |
| `T`              | Seleccionar pistas              |
| `O`              | Abrir archivo (explorador nativo) |
| `U`              | Abrir URL / YouTube / torrent   |
| `A`              | Cambiar relación de aspecto     |
| `+` / `=` / `-`  | Zoom + / −                      |
| `,` / `.`        | Frame atrás / adelante          |
| `[` / `]`        | Velocidad − / +                 |
| `Backspace`      | Velocidad 1x                    |
| `I`              | Estadísticas                    |
| `?`              | Ayuda                           |
| `Q`              | Salir                           |
| `Esc`            | Cerrar overlay                  |

También se puede pasar una fuente como primer argumento:
`playnow <archivo|url|magnet>`.

## Requisitos

- **Rust** (edición 2024) y un compositor **Wayland** o **X11**.
- **libmpv** (mpv ≥ 0.32 con `--render`/libmpv API; probado con mpv 0.42).
- Para YouTube no hace falta nada extra (resolución InnerTube incrustada vía
  `innertube-rs`); `yt-dlp` se usa solo como respaldo si la instalación
  existe: `pip install --user yt-dlp`.
- Para torrents no hace falta nada extra (van incrustados vía `librqbit`).

## Compilar y ejecutar

```sh
cargo build --release
./target/release/playnow                 # ventana vacía
./target/release/playnow ruta/archivo.mkv
./target/release/playnow https://www.youtube.com/watch?v=...
./target/release/playnow 'magnet:?xt=urn:btih:...'
```

## Pruebas

```sh
cargo test --workspace
```

Incluye pruebas de integración del motor (reproducción, pistas, seek, aspect),
una prueba end-to-end de torrents (siembra local + servidor HTTP con Range) y
una prueba de UI **headless** (`renders_player_ui_offscreen`): crea el
`PlayerView` en un contexto de GPUI sin ventana visible, lo reproduce con el
motor real, rasteriza off-screen con el renderer wgpu y guarda un PNG en
`target/tmp/ui-headless.png` (requiere un adaptador GPU; con
`PLAYNOW_NO_VIDEO=1` captura el estado vacío).

## Limitaciones conocidas

- El render es **software** (`vo=libmpv`, formato `bgr0`): en 4K/HEVC el uso de
  CPU es mayor que con un renderizador GPU.
- YouTube se resuelve con la API InnerTube (cliente MWEB); si YouTube cambia
  algo, el respaldo es `yt-dlp` (no instalado por defecto).
- El streaming de torrents sirve el **archivo mayor** del torrent (casi siempre
  el vídeo); la selección de pista se hace una vez reproducido.
- En patrones sintéticos muy saturados (p. ej. `testsrc2`) el conversor de color
  de mpv puede desplazar ligeramente los colores; en contenido real no se
  aprecia.

## Arquitectura

```
crates/
  mpv-engine/   Wrapper seguro de libmpv (FFI propio): hilo dedicado, comandos
                por canal, eventos por callback, render software (bgr0) a
                resolución nativa, estado y pistas.
  playnow/      UI GPUI:
    main.rs       entry point, keymap global, canal UI, ventana.
    app.rs        PlayerView: estado, eventos, overlays, acciones.
    controls.rs   barra de controles + seek bar.
    overlays.rs   pistas / ayuda / stats / URL / menú contextual.
    native_dialog.rs selector de archivos nativo (portal → kdialog → zenity).
    youtube.rs    resolución de YouTube vía yt-dlp.
    torrent.rs    librqbit + servidor HTTP local (Range/206).
    snapshot.rs   captura PNG del frame actual.
```

El motor entrega frames **BGRA** exactamente en el layout que espera el atlas
de GPUI, por lo que se muestran sin conversión; la captura PNG convierte a
RGBA.

## Licencia

GPL-3.0-only.
