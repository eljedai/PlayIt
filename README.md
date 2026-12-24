# PlayNow

Reproductor multimedia para **Linux** escrito en **Rust** con UI en **GPUI** y
motor de reproducción vía **libmpv**. Reproduce prácticamente cualquier
archivo o stream, con selección de pistas, captura, avance frame a frame,
zoom, relación de aspecto, YouTube, torrents y descarga de vídeo.

## Características

- **Cualquier formato**: todo lo que soporte mpv/ffmpeg (Matroska, MP4, AVI,
  WebM, Ogg, MP3, FLAC, …) más streams HTTP/HTTPS y URLs.
- **Pistas**: selección de pista de video, audio y subtítulos (incluidos
  externos), con opción de desactivar audio/subtítulos.
- **Captura (snapshot)**: guarda el frame actual como PNG en
  `~/Pictures/PlayNow`.
- **Frame a frame**: avance/retroceso cuadro a cuadro (pausa automática).
- **Zoom por pasos** y **paneo**, más **submenú de relación de aspecto**
  (Auto —la del propio medio, por defecto—, 16:9, 4:3, 1:1, 16:10,
  2.35:1).
- **Vídeo vertical y rotado**: los frames se rotan según los metadatos de
  orientación y se encajan centrados (pillarbox/letterbox) respetando su
  relación de aspecto. El render se hace al tamaño de la ventana, no a la
  resolución nativa del vídeo (un 4K en una ventana 720p mueve ~9 veces
  menos píxeles), así que 4K/60 de YouTube o torrents van fluidos.
- **Velocidad de reproducción** (0.1x pasos, reset a 1x).
- **YouTube**: resuelve el stream sin `yt-dlp` (API InnerTube vía
  `innertube-rs`): vídeo y audio llegan como flujos separados y mpv los
  reproduce sincronizados. `yt-dlp` queda como respaldo opcional.
- **Torrents**: streaming desde enlaces *magnet*, archivos `.torrent` o URLs,
  usando `librqbit` servido por un servidor HTTP local con soporte `Range`.
- **Descargar vídeo** (`D` o menú contextual): guarda en
  `$XDG_VIDEOS_DIR/PlayNow` (p. ej. `~/Vídeos/PlayNow`).
  - **YouTube** a máxima calidad: mejor resolución/fps disponible y mejor
    pista de audio (prefiriendo la pista por defecto), sin recodificar
    (`ffmpeg -c copy` a MKV).
  - **Torrents**: descarga el torrent en una carpeta propia bajo el destino
    y deja el archivo mayor; si ya se está reproduciendo (streaming desde
    la carpeta temporal), espera a que se complete y copia el vídeo.
  - Progreso en una pastilla abajo a la derecha (encima de la barra de
    controles) y aviso al terminar con la ruta del archivo.
- **Barra de controles translúcida** con seek bar arrastrable, que se
  auto-oculta: botones circulares centrados (−10 s, play/pausa, +10 s),
  tiempo a la izquierda y, a la derecha, silenciar, **slider de volumen**
  arrastrable y botón de menú.
- **Menú contextual** (clic derecho, botón `⋮` o `Shift+F10`) con el resto
  de las opciones: abrir archivo, URL/torrent, pegar, pistas, aspecto,
  descargar vídeo, zoom, estadísticas, ayuda y salir.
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
| `A`              | Elegir relación de aspecto (submenú) |
| `D`              | Descargar vídeo (YouTube / torrent) |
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
- **ffmpeg** en el `PATH` solo para **descargar de YouTube** (remux sin
  recodificar a MKV); reproducir y descargar torrents no lo necesita.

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
pruebas end-to-end de torrents (siembra local, servidor HTTP con Range y
descarga completa seeder → cliente) y de descarga de YouTube (ignoradas por
red: `cargo test -p playnow -- --ignored`), y pruebas de UI **headless**
(`renders_player_ui_offscreen`): crea el
`PlayerView` en un contexto de GPUI sin ventana visible, lo reproduce con el
motor real, rasteriza off-screen con el renderer wgpu y guarda un PNG en
`target/tmp/ui-headless.png` (requiere un adaptador GPU; con
`PLAYNOW_NO_VIDEO=1` captura el estado vacío).

## Limitaciones conocidas

- El render es **software** (`vo=libmpv`, formato `bgr0`) al tamaño de la
  ventana (no al nativo): la decodificación sigue siendo por CPU, así que
  en 4K/HEVC muy exigente el uso de CPU es mayor que con GPU y puede
  saltarse algún frame; en 1080p/1440p va holgado.
- La rotación por metadatos (vídeos de móvil) la aplica el motor al frame
  renderizado porque el backend software de libmpv (mpv 0.42) no la
  aplica; la orientación es correcta también con `Zoom` y aspecto.
- YouTube se resuelve con la API InnerTube (cliente MWEB); si YouTube cambia
  algo, el respaldo es `yt-dlp` (no instalado por defecto).
- El streaming de torrents sirve el **archivo mayor** del torrent (casi siempre
  el vídeo); la selección de pista se hace una vez reproducido. La descarga
  de un torrent nuevo baja el torrent completo a su propia carpeta dentro de
  `PlayNow/`.
- Las descargas de YouTube usan **MKV** (contenedor universal sin recodificar:
  VP9/AV1/H.264 + Opus/AAC) y necesitan `ffmpeg`; si falta, el aviso lo indica.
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
