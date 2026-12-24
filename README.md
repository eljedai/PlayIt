<p align="center">
  <b>Reproductor multimedia para Linux.</b><br>
  Vídeo, música, YouTube, torrents y listas en una sola ventana.<br>
  Rápido, ligero, nativo y con el código abierto.
</p>

<p align="center">
  <img alt="Linux" src="https://img.shields.io/badge/Linux-Wayland%20%7C%20X11-FCC624?logo=linux&logoColor=black">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-Stable-000000?logo=rust&logoColor=white">
  <img alt="GPUI" src="https://img.shields.io/badge/Interfaz-GPUI-7C3AED">
  <img alt="libmpv" src="https://img.shields.io/badge/Motor-libmpv-3B82F6">
  <img alt="AGPL-3.0" src="https://img.shields.io/badge/Licencia-AGPLv3-blue">
</p>

<p align="center">
  <a href="https://github.com/eljedai/PlayIt/releases/latest/download/PlayIt-x86_64.AppImage">
    <img src="https://img.shields.io/badge/Descargar-AppImage-22D3EE?style=for-the-badge" alt="Descargar AppImage">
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

Descarga el [último AppImage](https://github.com/eljedai/PlayIt/releases/latest/download/PlayIt-x86_64.AppImage), hazlo ejecutable y ejecútalo:

```bash
chmod +x PlayIt-x86_64.AppImage
./PlayIt-x86_64.AppImage
```

El AppImage es **autocontenido**: incluye `libmpv` y `ffmpeg`, así que no hace falta instalar nada más.

## Licencia

PlayIt se distribuye bajo **GNU Affero General Public License v3.0 (AGPL-3.0)**. El texto completo está en [LICENSE](LICENSE).

Desarrollado por **elJedAI** · Betatester: **Brau Tecno** · [github.com/eljedai/PlayIt](https://github.com/eljedai/PlayIt)
