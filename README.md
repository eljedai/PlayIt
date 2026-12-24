<p align="center">
  <b>Reproductor multimedia para Linux.</b><br>
  Vídeo, música, YouTube, torrents y listas en una sola ventana.<br>
  Rápido, ligero, nativo y con el código abierto.
</p>

<p align="center">
  <img alt="Linux" src="https://img.shields.io/badge/Linux-Wayland%20%7C%20X11-FCC624?logo=linux&logoColor=black">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2024-000000?logo=rust&logoColor=white">
  <img alt="GPUI" src="https://img.shields.io/badge/Interfaz-GPUI-7C3AED">
  <img alt="libmpv" src="https://img.shields.io/badge/Motor-libmpv-3B82F6">
  <img alt="AGPL-3.0" src="https://img.shields.io/badge/Licencia-AGPLv3-blue">
</p>

<p align="center">
  <a href="https://github.com/eljedai/PlayIt/releases/latest/download/PlayIt-x86_64.AppImage">
    <img src="https://img.shields.io/badge/Descargar-AppImage-22D3EE?style=for-the-badge" alt="Descargar AppImage">
  </a>
  <a href="#compilar">
    <img src="https://img.shields.io/badge/Compilar-Cargo-EA580C?style=for-the-badge&logo=rust&logoColor=white" alt="Compilar con Cargo">
  </a>
</p>

## ¿Qué es PlayIt?

PlayIt es un reproductor multimedia para **Linux** escrito en **Rust** con interfaz **GPUI** y motor de reproducción **libmpv**. Reproduce prácticamente cualquier archivo o stream, con selección de pistas, captura, zoom, lista de reproducción, picture-in-picture, YouTube y torrents integrados.

## Capturas

<p align="center">
  <img src="docs/screenshots/inicio.png" alt="Pantalla de inicio de PlayIt" width="100%">
</p>
<p align="center">
  <sub><b>Pantalla de inicio</b> · PlayIt sin medio cargado, con sus controles</sub>
</p>

## Características

- **Cualquier formato**: Matroska, MP4, AVI, WebM, Ogg, MP3, FLAC, streams HTTP/HTTPS y prácticamente todo lo que soporte mpv/ffmpeg.
- **YouTube integrado**: selector de calidad con todas las resoluciones/fps disponibles (4K60, 1440p60, 1080p60, 720p…) y cambio de calidad al vuelo sin perder la posición. No necesita instalar nada aparte para reproducir.
- **Torrents integrados**: streaming desde enlaces *magnet*, archivos `.torrent` o URLs `.torrent`, con seek y servidor local incluido.
- **Descargas** (`D`): guarda el vídeo actual en tu carpeta de descargas. En YouTube a máxima calidad (MKV sin recodificar) y en torrents descarga el torrent completo. Panel con **barra de progreso, porcentaje/bytes y botón Cancelar**.
- **Controles completos**: barra translúcida con seek arrastrable, play/pausa, −10 s / +10 s circulares, volumen arrastrable, silenciar, PiP, pantalla completa y menú contextual.
- **Pistas de audio y subtítulos**: selección desde submenús y menú rápido; subtítulos externos.
- **Pantalla de inicio**: ilustración de PlayIt mientras no hay nada cargado, sin pantalla negra.
- **Reanudar reproducción**: recuerda el punto de cada vídeo y pregunta si continuar o empezar de nuevo.
- **Lista de reproducción**: M3U/M3U8/PLS locales y remotos, arrastrar y soltar varios archivos, y avance automático.
- **Extras**: captura PNG (`S`), zoom, relación de aspecto, velocidad de reproducción, frame a frame, estadísticas y atajos de teclado editables.
- **Picture-in-picture**: ventana siempre encima (Wayland `wlr-layer-shell` o ventana popup en X11).

## Instalación

### AppImage (recomendado)

Descarga el [último AppImage](https://github.com/eljedai/PlayIt/releases/latest/download/PlayIt-x86_64.AppImage), hazlo ejecutable y ejecútalo:

```bash
chmod +x PlayIt-x86_64.AppImage
./PlayIt-x86_64.AppImage
```

El AppImage es **autocontenido**: incluye `libmpv` y `ffmpeg`, así que no hace falta instalar nada más.

### Dependencias del sistema (solo binario suelto)

Si usas el binario suelto en vez del AppImage, PlayIt necesita **mpv/libmpv** para reproducir. Para **descargar vídeos de YouTube** necesita además **ffmpeg**; el resto (YouTube, torrents, listas, etc.) ya va incluido en la app.

**CachyOS / Arch Linux**

```bash
sudo pacman -S --needed mpv ffmpeg
```

**Debian / Ubuntu**

```bash
sudo apt update
sudo apt install mpv ffmpeg
```

**Fedora**

```bash
sudo dnf install mpv ffmpeg
```

> En Fedora, si `ffmpeg` no está en los repositorios activados, instálalo desde RPM Fusion.

### Ejecutar el binario suelto

Descarga el binario desde [Releases](https://github.com/eljedai/PlayIt/releases/latest), hazlo ejecutable y ejecútalo:

```bash
chmod +x playit
./playit
```

También puedes pasarle un archivo, URL, magnet o lista como primer argumento:

```bash
./playit pelicula.mkv
./playit "https://www.youtube.com/watch?v=..."
./playit "magnet:?xt=urn:btih:..."
./playit lista.m3u
```

## Compilar

Si prefieres compilarlo tú mismo necesitas **Rust 1.85 o superior (edición 2024)**, `cargo`, `pkg-config` y las dependencias de desarrollo de libmpv y del entorno gráfico.

**CachyOS / Arch Linux**

```bash
sudo pacman -S --needed rust pkgconf base-devel mpv ffmpeg openssl freetype2 \
  fontconfig wayland libxkbcommon libxkbcommon-x11 libxcb libx11
```

**Debian / Ubuntu**

```bash
sudo apt update
sudo apt install build-essential pkg-config mpv ffmpeg libmpv-dev libssl-dev \
  libfreetype-dev libfontconfig-dev libwayland-dev libxkbcommon-dev \
  libxkbcommon-x11-dev libx11-dev libxcb1-dev
```

**Fedora**

```bash
sudo dnf install gcc pkgconf-pkg-config mpv ffmpeg mpv-libs-devel openssl-devel \
  freetype-devel fontconfig-devel wayland-devel libxkbcommon-devel \
  libxkbcommon-x11-devel libX11-devel libxcb-devel
```

Si tu distribución trae un Rust antiguo, instala la toolchain actual con [rustup](https://rustup.rs/):

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Después clona el repositorio y compila:

```bash
git clone https://github.com/eljedai/PlayIt.git
cd PlayIt
cargo build --release -p playit
./target/release/playit
```

Para ejecutar las pruebas:

```bash
cargo test --workspace
```

## Atajos principales

| Tecla | Acción |
| --- | --- |
| `Espacio` | Reproducir / pausar |
| `←` / `→` | Retroceder / avanzar 10 s |
| `↑` / `↓` | Volumen ±2 % |
| `O` | Abrir archivo |
| `U` | Abrir URL / YouTube / torrent |
| `Ctrl+V` | Pegar y abrir |
| `D` | Descargar vídeo (YouTube / torrent) |
| `F` | Pantalla completa |
| `S` | Captura PNG |
| `M` | Silenciar |
| `Esc` | Cerrar overlay |
| `Q` | Salir |

Los atajos se pueden cambiar desde **Menú → Atajos de teclado**.

## Licencia

PlayIt se distribuye bajo **GNU Affero General Public License v3.0 (AGPL-3.0)**. El texto completo está en [LICENSE](LICENSE).

Desarrollado por **elJedAI** · Betatester: **Brau Tecno** · [github.com/eljedai/PlayIt](https://github.com/eljedai/PlayIt)
