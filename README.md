# LibreMusic

**Tu música, en tu servidor y sin pérdida.**

LibreMusic es un proyecto de streaming musical autohospedado para escuchar tu biblioteca FLAC desde el PC y, más adelante, desde el celular. La idea es empezar en `localhost` con tu propia colección y llegar a una experiencia tipo Spotify o Feishin, con dos cuentas independientes, playlists y favoritos.

> **Estado: versión de desarrollo para Windows.** Biblioteca y reproductor nativos, búsqueda remota y descargas en cuarentena. La red está desactivada de forma predeterminada. Falta validar una transferencia autorizada con un par real y preparar el instalador.

## Abrir la aplicación en Windows

Requiere Rust estable MSVC, herramientas de compilación de C++, Node.js 22.12+ con npm y WebView2. Desde la raíz, en PowerShell:

```powershell
# Solo en la primera instalación, con Docker Desktop abierto:
.\scripts\setup.ps1
# Compilar y abrir después de instalar o cambiar código:
.\scripts\desktop.ps1 -Build
# Para volver a abrir sin recompilar:
.\scripts\desktop.ps1
```

El lanzador inicia un servidor temporal en la dirección local de `.env` y lo cierra al salir de la ventana. No instala servicios. Para escuchar música no necesitas mantener Docker abierto. Copia tus FLAC a `data/music/` y pulsa **Actualizar biblioteca**. Usa **Ctrl+F** para buscar. Los favoritos se guardan en el perfil local de la aplicación.

### Organizar tu música

Usa **…** junto a una pista para añadirla a una playlist nueva o existente, reproducirla después de la actual o enviarla al final de la cola. Cada canción aparece una sola vez por lista. Las flechas cambian el orden y **×** quita una pista sin borrar el FLAC.

**Reproducir lista** copia el orden de la playlist a la cola. Puedes editar ambas por separado. Vaciar la cola detiene la reproducción. El orden y las playlists se conservan en el perfil local de Windows, no en SQLite.

### Buscar FLAC en red (opcional, Windows)

Solo para material propio, libre o que tengas permiso de descargar. Soulseek es una red P2P: las consultas salen del equipo y los pares pueden conocer tu IP. No se publican puertos P2P ni se configuran carpetas compartidas.

1. Cierra LibreMusic y abre Docker Desktop. En `.env` conserva `SLSKD_PASSWORD` (contraseña local de la interfaz de slskd). Añade o actualiza las tres variables siguientes con tus datos de Soulseek. No pegues credenciales en el chat ni en `.env.example`. Docker y los administradores locales pueden ver las variables del contenedor.

   ```dotenv
   SLSKD_NO_CONNECT=false
   SLSKD_SLSK_USERNAME='tu_usuario'
   SLSKD_SLSK_PASSWORD='tu_contraseña'
   ```

2. Ejecuta `.\scripts\setup.ps1` y después `.\scripts\desktop.ps1` (añade `-Build` si cambió el código). No recrees el contenedor durante una transferencia: su estado interno es temporal.
3. Pulsa **Buscar en red**, escribe al menos tres caracteres y pulsa **Buscar FLAC**. La búsqueda local nunca se envía automáticamente. Solo se ofrecen resultados FLAC de hasta 512 MiB. Los identificadores caducan tras diez minutos o al completar otra búsqueda.
4. Elige **Escuchar** o **Descargar** y confirma que tienes permiso. En **Descargas** verás el progreso. En ambos casos se transfiere y verifica el FLAC completo antes de reproducirlo. No hay reproducción directa desde un par.
   - **Escuchar** inicia la reproducción automáticamente sin añadir la pista a la biblioteca. Solo se admite una escucha temporal a la vez. Usa la **X** de la barra inferior para terminarla. Al terminar o cambiar de pista se libera la copia temporal; el servidor también la descarta tras 30 minutos sin lecturas.
   - **Descargar** guarda la pista en la biblioteca y habilita **Reproducir**.
5. Para volver al modo local, cambia `SLSKD_NO_CONNECT=true`, cierra la aplicación y vuelve a ejecutar `.\scripts\setup.ps1`.

Reserva `data/downloads` **exclusivamente** para cuarentena. No guardes documentos allí: se eliminan archivos no permitidos y FLAC rechazados. `incomplete/` pertenece a slskd; `complete/` se revisa antes de publicar en `data/music`. Si no hay resultados, comprueba la sesión en `http://127.0.0.1:5030` (usuario local `slskd`).

Para verificar el flujo sin red P2P, con Python 3 y los binarios ya compilados, ejecuta `powershell.exe -NoProfile -File scripts/verify_remote.ps1`. Añade `-Listen` para verificar la escucha temporal y su limpieza. Usa un perfil, una base de datos y un tono de prueba aislados. No interactúes con la ventana de prueba.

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
