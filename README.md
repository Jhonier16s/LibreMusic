# LibreMusic

**Tu música, en tu servidor y sin pérdida.**

LibreMusic es un proyecto de streaming musical autohospedado para escuchar tu biblioteca FLAC desde el PC y, más adelante, desde el celular. La idea es empezar en `localhost` con tu propia colección y llegar a una experiencia tipo Spotify o Feishin, con dos cuentas independientes, playlists y favoritos.

> 🚧 **Estado: arranque del proyecto.** El repositorio está inicializado. La reproducción y las aplicaciones descritas abajo son objetivos del proyecto; todavía no hay una versión instalable.

## La experiencia que queremos construir

- **Escuchar en FLAC.** Reproducir archivos FLAC de 16 bits / 44,1 kHz sin transcodificarlos y poder saltar a cualquier punto de la pista.
- **Tener tu biblioteca a mano.** Explorar álbumes con sus carátulas, buscar canciones y controlar la reproducción con las teclas multimedia del PC.
- **Compartir el servidor, no la cuenta.** Dos personas podrán tener sus propios favoritos y playlists, con la opción de compartir una playlist cuando quieran.
- **Llevarte la música al celular.** Usar FLAC por Wi-Fi, Opus a 192 kbps en datos móviles y descargar playlists para escuchar sin conexión.

## Cómo funcionará

| Pieza | Función | Tecnología |
| --- | --- | --- |
| Servidor | Indexa la biblioteca, sirve carátulas WebP y transmite audio. | Rust, Axum, Tokio, SQLx y SQLite |
| Motor de audio | Reproduce de forma nativa con una caché progresiva en disco. | Rust, Symphonia o Rodio, y CPAL |
| App de escritorio | Reúne biblioteca, álbumes, descargas y reproductor. | Tauri v2, React, TypeScript y Tailwind CSS |
| App móvil | Ofrece reproducción en segundo plano y modo sin conexión. | Expo y React Native |

El servidor enviará el FLAC original y admitirá solicitudes HTTP por rangos para buscar dentro de una pista. Cuando el cliente pida Opus, FFmpeg hará la conversión al vuelo. Las descargas de `slskd` pasarán por cuarentena antes de entrar a la biblioteca: se validará el audio y se volverán a codificar las carátulas a WebP.

## Hoja de ruta

| Fase | Hito |
| :---: | --- |
| 0 | Preparar el workspace de Rust y levantar `slskd` en Docker local. |
| 1 | **Primera escucha:** poner unos FLAC en `data/music`, indexarlos y reproducirlos desde `localhost`. |
| 2 | Completar la app de escritorio con búsqueda, descargas en cuarentena y controles multimedia. |
| 3 | Añadir dos cuentas, playlists, favoritos, streaming Opus y acceso por LAN o Tailscale. |
| 4 | Llevar LibreMusic al celular con reproducción en segundo plano y modo sin conexión. |
| 5 | Mantener el servidor en línea desde una instancia ARM64, con acceso privado y copias de seguridad. |

**El primer hito es sencillo:** que puedas poner dos o tres FLAC en `data/music`, darle play y escuchar tu biblioteca desde tu propio servidor.
