# PlayIt

Reproductor multimedia para **Linux** escrito en **Rust** con UI en **GPUI** y
motor de reproducción vía **libmpv**. Reproduce prácticamente cualquier
archivo o stream, con selección de pistas, captura, avance frame a frame,
zoom, relación de aspecto, YouTube, torrents, descargas, lista de
reproducción y picture-in-picture.

## Características

- **Cualquier formato**: todo lo que soporte mpv/ffmpeg (Matroska, MP4, AVI,
  WebM, Ogg, MP3, FLAC, …) más streams HTTP/HTTPS y URLs.
- **Pistas**: selección de pista de video, audio y subtítulos (incluidos
  externos) desde submenús **Audio**, **Subtítulos** (con «Sin subtítulos») y
  desde el overlay de pistas; opción de desactivar audio/subtítulos.
- **Captura (snapshot)**: guarda el frame actual como PNG
  (`playit-AAAAMMDD-HHMMSS.png`) en la carpeta de **descargas del usuario**
  (`$XDG_DOWNLOAD_DIR`, p. ej. `~/Descargas`).
- **Frame a frame**: avance/retroceso cuadro a cuadro (`, ` / `.` por
  defecto; pausa automática).
- **Zoom**: submenú **Zoom** (acercar, alejar, restablecer), sin atajos en
  sus etiquetas; los atajos por defecto son `Alt + +` y `Alt + −` y se
  cambian desde el diálogo de atajos.
- **Vídeo vertical y rotado**: los frames se rotan según los metadatos de
  orientación y se encajan centrados (pillarbox/letterbox) respetando su
  relación de aspecto. El render se hace al tamaño de la ventana, no a la
  resolución nativa del vídeo (un 4K en una ventana 720p mueve ~9 veces
  menos píxeles), así que 4K/60 de YouTube o torrents van fluidos.
- **Velocidad de reproducción** (0.1x pasos, reset a 1x).
- **YouTube**: resuelve el stream sin `yt-dlp` (API InnerTube vía
  `innertube-rs`): vídeo y audio llegan como flujos separados y mpv los
  reproduce sincronizados. `yt-dlp` queda como respaldo opcional.
  - Al detectar una URL de YouTube aparece el **selector de calidad** con
    todas las resoluciones/fps disponibles (4K60, 1440p60, 1080p60, 720p…).
  - El submenú **Calidad de YouTube** del menú contextual permite cambiarla
    al vuelo **sin perder la posición de reproducción** (sigue por donde
    iba).
  - El audio es siempre la mejor pista (prefiriendo la pista por defecto).
- **Torrents**: streaming desde enlaces *magnet*, archivos `.torrent` o URLs
  `.torrent`, usando `librqbit` servido por un servidor HTTP local con soporte
  `Range`. A los *magnet* sin trackers útiles se les añaden trackers públicos
  de respaldo y la resolución de metadata tiene tiempo límite (con aviso si
  falla).
- **Descargar vídeo** (`D` o menú contextual): guarda en la **carpeta de
  descargas del usuario** (`$XDG_DOWNLOAD_DIR`, p. ej. `~/Descargas`).
  - **YouTube** a máxima calidad siempre: mejor resolución/fps disponible y
    mejor pista de audio (prefiriendo la pista por defecto), sin recodificar
    (`ffmpeg -c copy` a MKV). La descarga HTTP va **por rangos en paralelo**
    (8 conexiones, trozos de 8 MiB): evita el límite de ~4 MB/s por conexión
    de googlevideo (un 4K completo de 1,7 GB en ~7 s).
  - **Torrents**: descarga el torrent en una carpeta propia en descargas y
    deja el archivo mayor; si ya se está reproduciendo (streaming desde la
    carpeta temporal), espera a que se complete y copia el vídeo.
  - Progreso en una pastilla abajo a la derecha (encima de la barra de
    controles) y aviso al terminar con la ruta del archivo.
- **Reanudar reproducción**: se recuerda **siempre** el punto de cada vídeo
  (archivos locales y YouTube). Al volver a abrirlo se pregunta
  **«Continuar desde M:SS»** o **«Iniciar de nuevo»**. Las posiciones se
  guardan en `$XDG_DATA_HOME/playit/positions.json` (p. ej.
  `~/.local/share/playit/positions.json`).
- **Lista de reproducción** (submenú **Lista de reproducción**): añadir el
  archivo actual, añadir archivo(s) con el selector nativo, vaciar lista y
  elegir cualquier entrada. Se avanza automáticamente al terminar cada
  elemento.
  - **Lectura de M3U/M3U8/PLS**: abrir un `.m3u`/`.m3u8`/`.pls` local lo
    importa como lista (`#EXTINF` con atributos entrecomillados y comas en
    el título, rutas relativas al archivo, PLS `FileN`/`TitleN`). También se
    pueden importar **listas remotas** `http(s)://…m3u|m3u8|pls` (se
    descargan en segundo plano y sus entradas relativas se resuelven contra
    la URL). Los `.m3u8` con etiquetas HLS (`#EXT-X-…`) se reproducen como
    stream HLS. Las listas largas (p. ej. IPTV) usan una **ventana
    deslizante** en el submenú. Soltar **varios archivos** a la vez crea una
    lista con ellos.
- **Picture-in-picture**: el icono PiP abre una ventanita siempre encima con
  el vídeo (en Wayland como superficie `wlr-layer-shell` anclada abajo a la
  derecha; en X11 como ventana popup en la esquina) y **oculta el vídeo de la
  ventana grande** (que muestra un aviso). Clic izquierdo pausa/reanuda;
  doble clic o clic derecho la cierran y devuelven el vídeo a la ventana
  principal.
- **Barra de controles translúcida** con seek bar arrastrable, que se
  auto-oculta: botones circulares centrados (−10 s, play/pausa, +10 s),
  tiempo a la izquierda y, a la derecha, silenciar, **slider de volumen**
  arrastrable, iconos de **acceso rápido** y botón de menú. El icono de
  **audio** solo aparece si el medio tiene pistas de audio y el de
  **subtítulos** solo si tiene subtítulos (con las pistas que haya); PiP y
  pantalla completa están siempre. **Doble clic** sobre el vídeo también
  alterna pantalla completa.
- **Menú contextual por submenús** (clic derecho, botón `⋮` o `Shift+F10`):
  - Abrir archivo… · Abrir URL / torrent…
  - **Audio ›** y **Subtítulos ›** (siempre en el menú; listan las pistas
    que haya e incluyen «Sin audio» / «Sin subtítulos») ·
    **Relación de aspecto ›** (Auto, 16:9, 4:3, 1:1, 16:10, 2.35:1) ·
    **Calidad de YouTube ›** · **Lista de reproducción ›** · **Zoom ›**
  - Descargar vídeo · Estadísticas · Información de PlayIt · Salir
  - **Atajos de teclado** abre un **diálogo** propio (no un submenú).
  Los submenús se despliegan junto al menú (flyout) **al pasar el ratón
  (hover)** sobre la entrada (también con clic o →), sin cambiar de pantalla;
  al pasar a otra entrada con submenú se cambia directamente, y sobre una sin
  submenú se cierra.
- **Atajos de teclado editables**: el diálogo **Atajos de teclado** lista
  todas las acciones en dos columnas con su tecla; al pulsar una (o Enter)
  se captura la nueva combinación (si choca con otra acción, se intercambian;
  Esc cancela la captura) y **Restablecer atajos** vuelve a los valores por
  defecto. Se guardan en `$XDG_CONFIG_HOME/playit/shortcuts.json`
  (p. ej. `~/.config/playit/shortcuts.json`).
- **Ctrl+V** pega del portapapeles y abre la URL/magnet/ruta; también se
  puede **arrastrar y soltar** archivos sobre la ventana (si se está
  reproduciendo algo, cambia al nuevo; varios archivos crean una lista) y la
  **rueda del ratón** ajusta el volumen.
- **Overlays**: pistas, estadísticas, abrir
  URL, selector de calidad de YouTube, diálogo de reanudar, información de la
  app, menú contextual con submenús y ventana PiP.
- **Abrir archivo** usa el explorador **nativo** del escritorio
  (xdg-desktop-portal → kdialog → zenity).
- **Toasts** de estado y título de ventana sincronizado con el medio.

## Atajos de teclado (por defecto, editables)

| Tecla            | Acción                          |
| ---------------- | ------------------------------- |
| `Espacio`        | Reproducir / pausar             |
| `←` / `→`        | Retroceder / avanzar 10 s       |
| `↑` / `↓`        | Volumen ±2%                     |
| `Ctrl+V`         | Pegar y abrir (URL, magnet, ruta) |
| `Clic derecho`   | Menú contextual                 |
| `Shift+F10`      | Menú contextual (teclado)       |
| Rueda            | Volumen ±2.5%                   |
| Arrastrar archivo| Abrir al soltarlo (varios = lista; cambia el vídeo actual) |
| Doble clic       | Pantalla completa               |
| `M`              | Silenciar                       |
| `F`              | Pantalla completa               |
| `S`              | Captura (PNG)                   |
| `T`              | Todas las pistas                |
| `O`              | Abrir archivo (explorador nativo) |
| `U`              | Abrir URL / YouTube / torrent   |
| `A`              | Elegir relación de aspecto (submenú) |
| `D`              | Descargar vídeo (YouTube / torrent) |
| `Alt` + `+` / `-`| Zoom + / −                      |
| `,` / `.`        | Frame atrás / adelante          |
| `[` / `]`        | Velocidad − / +                 |
| `Backspace`      | Velocidad 1x                    |
| `I`              | Estadísticas                    |
| `Q`              | Salir                           |
| `Esc`            | Cerrar overlay                  |

Los atajos de teclado se cambian desde **Menú → Atajos de teclado** (diálogo).

También se puede pasar una fuente como primer argumento:
`playit <archivo|url|magnet|lista.m3u>`.

## Información de la app

El diálogo **Información de PlayIt** (Menú → Información de PlayIt) muestra
solo:

```
PlayIt 1.0.0
Desarrollado por: El Jedai
Betatester: Brau Tecno
```

## Requisitos

- **Rust** (edición 2024) y un compositor **Wayland** o **X11**.
- **libmpv** (mpv ≥ 0.32 con `--render`/libmpv API; probado con mpv 0.42).
- Para YouTube no hace falta nada extra (resolución InnerTube incrustada vía
  `innertube-rs`); `yt-dlp` se usa solo como respaldo si la instalación
  existe: `pip install --user yt-dlp`.
- Para torrents no hace falta nada extra (van incrustados vía `librqbit`).
- **ffmpeg** en el `PATH` solo para **descargar de YouTube** (remux sin
  recodificar a MKV); reproducir y descargar torrents no lo necesita.
- **PiP**: en Wayland necesita soporte de `wlr-layer-shell` (KWin, Sway,
  Hyprland, …); si el compositor no lo ofrece se usa una ventana popup.

## Compilar y ejecutar

```sh
cargo build --release -p playit
./target/release/playit                 # ventana vacía
./target/release/playit ruta/archivo.mkv
./target/release/playit https://www.youtube.com/watch?v=...
./target/release/playit 'magnet:?xt=urn:btih:...'
./target/release/playit ruta/lista.m3u
```

## Pruebas

```sh
cargo test --workspace
```

Incluye pruebas de integración del motor (reproducción, pistas, seek, aspect,
reemplazo en caliente), pruebas end-to-end de torrents (siembra local,
servidor HTTP con Range y descarga completa seeder → cliente), ranking de
calidades de YouTube y descarga de YouTube (ignoradas por red:
`cargo test -p playit -- --ignored`), parser M3U/M3U8, memoria de posiciones,
atajos, y pruebas de UI **headless** (`renders_player_ui_offscreen` y más):
crean el `PlayerView` en un contexto de GPUI sin ventana visible, reproducen
con el motor real, rasterizan off-screen con el renderer wgpu y guardan PNGs
de verificación en `target/tmp/ui-headless*.png` (menú y submenús, calidad,
atajos, lista, reanudar, info, vertical/rotado, PiP…). Requiere un adaptador
GPU; con `PLAYIT_NO_VIDEO=1` captura el estado vacío.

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
  la carpeta de descargas.
- Las descargas de YouTube usan **MKV** (contenedor universal sin recodificar:
  VP9/AV1/H.264 + Opus/AAC) y necesitan `ffmpeg`; si falta, el aviso lo indica.
- En PiP la ventanita queda anclada abajo a la derecha (no es arrastrable) y
  ocupa el render mientras está activa; al cerrarla, la ventana principal
  recupera su resolución nativa de render.
- Las posiciones se guardan para archivos locales y YouTube; los torrents y
  streams en directo no recuerdan posición.
- En patrones sintéticos muy saturados (p. ej. `testsrc2`) el conversor de color
  de mpv puede desplazar ligeramente los colores; en contenido real no se
  aprecia.

## Arquitectura

```
crates/
  mpv-engine/   Wrapper seguro de libmpv (FFI propio): hilo dedicado, comandos
                por canal, eventos por callback, render software (bgr0),
                rotación, tamaño de render configurable, estado y pistas.
  playit/       UI GPUI:
    main.rs       entry point, acciones globales, canal UI, ventana.
    app.rs        PlayerView: estado, eventos, submenús, acciones.
    controls.rs   barra de controles + seek bar + iconos rápidos.
    overlays.rs   pistas / stats / URL / menú y submenús / diálogos.
    native_dialog.rs selector de archivos nativo (portal → kdialog → zenity).
    youtube.rs    resolución de YouTube (innertube-rs, cliente MWEB) y calidades.
    torrent.rs    librqbit + servidor HTTP local (Range/206) + descarga.
    download.rs   descarga YouTube por rangos en paralelo + remux ffmpeg.
    playlist.rs   entradas de lista y lectura M3U/M3U8.
    positions.rs  memoria de posiciones de reproducción.
    shortcuts.rs  atajos editables (tabla, JSON, aplicación a GPUI).
    pip.rs        ventana picture-in-picture (layer-shell / popup).
    paths.rs      directorios XDG (descargas, config, datos).
    snapshot.rs   captura PNG del frame actual.
```

El motor entrega frames **BGRA** exactamente en el layout que espera el atlas
de GPUI, por lo que se muestran sin conversión; la captura PNG convierte a
RGBA.

## Licencia

GPL-3.0-only.
