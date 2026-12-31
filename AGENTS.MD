# AGENTS.md — Self-Hosted Lossless Music Platform (Local-First -> Cloud-Ready)

Este archivo define la arquitectura, reglas técnicas, invariantes de seguridad y plan por fases del proyecto. Todo agente o desarrollador debe leer y respetar estas reglas antes de escribir código.

---

## 1. Visión y Principio de Diseño

Plataforma propia de streaming de música sin pérdida (**FLAC 16-bit/44.1 kHz**) para reemplazar Spotify a $0/mes, diseñada para dos usuarios independientes (cuentas, playlists y favoritos separados).

- **Local-First:** El MVP se desarrolla, prueba y usa primero en `localhost` en la PC del desarrollador.
- **Cloud-Ready sin refactor:** Prohibido hardcodear rutas absolutas, IPs o credenciales. Todo se configura por `.env` y `std::path::PathBuf` para compilar tanto en Windows/Linux (desarrollo local) como en Linux `aarch64` (Oracle Cloud Always Free en Fase 5).
- **Entregas escuchables:** Priorizar cortes verticales funcionales. El usuario debe poder reproducir música real desde la Fase 1.

---

## 2. Stack Tecnológico Oficial

| Capa | Tecnología | Notas obligatorias |
| :--- | :--- | :--- |
| **Monorepo** | Rust (Cargo Workspace) | MSRV estable actual. Sin `unwrap()`/`expect()` en código de producción. |
| **Backend (`server`)** | `axum` + `tokio` + `sqlx` (SQLite) | Un solo binario: API REST, auth, escáner, cuarentena, puente `slskd` y streaming. |
| **Metadatos e imágenes** | `lofty` + `image` (WebP) | Lectura de tags FLAC y re-codificación limpia de carátulas. |
| **Transcodificación** | `ffmpeg` (subproceso) | Solo para clientes que pidan Opus. FLAC se sirve crudo sin tocar. |
| **Descargas P2P** | `slskd` (Docker) | Único servicio externo. Aislado, sin root, modo pasivo, sin compartir/subir. |
| **Motor de Audio (`audio-engine`)** | `symphonia` (o `rodio`) + `cpal` + `souvlaki` | Reproducción nativa en Rust con buffer progresivo en disco y teclas multimedia. |
| **App Escritorio (`desktop`)** | **Tauri v2** (React + TypeScript + Tailwind) | UI rápida inspirada en **Feishin**. Prohibido Electron. |
| **App Móvil (`mobile`, Fase 4)** | React Native (Expo) | `react-native-track-player` + `expo-file-system`. |
| **Red remota (Fase 3/5)** | Tailscale | Túnel privado WireGuard. No exponer puertos públicos. |

---

## 3. Estructura del Monorepo

```text
/
├── AGENTS.md                   # Este documento (fuente de verdad)
├── ROADMAP.md                  # Checklist vivo de tareas y estado de cada fase
├── .env.example                # Variables de entorno documentadas
├── Cargo.toml                  # Workspace root
├── docker/
│   └── docker-compose.local.yml # slskd endurecido apuntando a ./data/downloads
├── data/                       # Ignorado en Git (.gitignore)
│   ├── downloads/              # Zona sucia (única carpeta que ve slskd)
│   ├── music/                  # Biblioteca limpia y validada (Artista/Álbum/Pista)
│   ├── covers/                 # Carátulas sanitizadas en .webp
│   └── db.sqlite               # Base de datos SQLite (modo WAL)
├── crates/
│   ├── shared/                 # DTOs, modelos de dominio, contratos API (serde)
│   ├── server/                 # Binario Axum + SQLite + cuarentena + slskd client + FFmpeg
│   └── audio-engine/           # Librería Rust de reproducción, cola, buffer temporal y teclas media
├── apps/
│   ├── desktop/                # App Tauri v2 (frontend React/TS + comandos Rust usando audio-engine)
│   └── mobile/                 # App Expo / React Native (Fase 4)
└── scripts/
    └── verify_phase.sh         # Smoke tests automatizados por fase
```

---

## 4. Invariantes de Arquitectura y Seguridad (NO NEGOCIABLES)

### 4.1. Cuarentena e Ingesta Segura (`/downloads` -> `/music`)
Todo archivo descargado por `slskd` se considera **no confiable** hasta pasar este pipeline en `server`:
1. **Whitelist estricta de extensiones:** Solo aceptar `.flac` (audio) y `.jpg`, `.jpeg`, `.png` (carátulas fuente). Ignorar y borrar cualquier otro archivo (`.exe`, `.bat`, `.sh`, `.zip`, `.scr`, etc.).
2. **Prevención de Path Traversal:** Sanitizar nombres de carpetas/archivos y verificar que toda ruta resuelta permanezca dentro de `DOWNLOADS_DIR` o `MUSIC_DIR`.
3. **Validación de Magic Bytes:** Leer los primeros 4 bytes del archivo de audio y exigir firma exacta `fLaC` (`0x66 0x4C 0x61 0x43`).
4. **Integridad de metadatos:** Validar que `lofty` pueda parsear cabeceras, duración y tags básicos sin errores.
5. **Sanitización de carátulas:** Extraer carátula embebida o imagen de carpeta, decodificar y **re-codificar a `.webp`** (máx. 800x800 px) eliminando metadatos EXIF/payloads ocultos. Guardarla en `COVERS_DIR/<album_hash>.webp`.
6. **Movimiento atómico:** Mover el `.flac` validado a `MUSIC_DIR/<Artista>/<Álbum>/<TrackNum - Título>.flac` e indexarlo en SQLite. Si falla cualquier paso, eliminar el archivo de cuarentena y registrar log estructurado (`tracing`).

### 4.2. Streaming Dual (FLAC vs. Opus)
- **FLAC puro (`GET /api/stream/:id`):**
  - Debe soportar **HTTP `206 Partial Content` (Byte-Range Requests)** con cabeceras `Accept-Ranges: bytes`, `Content-Range` y `Content-Length`.
  - Nunca cargar el archivo completo en RAM; usar streaming por chunks (`tokio::fs::File` + `ReaderStream`).
- **Opus transcodificado (`GET /api/stream/:id?format=opus&start=<segundos>`):**
  - NO usar HTTP Byte-Range en streams transcodificados.
  - Invocar `ffmpeg` con `-ss <segundos>` **antes** de `-i <ruta_flac>` para *seeking* instantáneo, salida `libopus` a `192k` en contenedor `ogg`/`webm` hacia `stdout`.
  - **Obligatorio:** Configurar `kill_on_drop(true)` en `tokio::process::Command` para matar el proceso `ffmpeg` inmediatamente si el cliente corta la conexión (cero procesos zombi).

### 4.3. Motor de Audio Nativo (`audio-engine`)
- **Prohibido** intentar implementar `Read + Seek` directo sobre un stream HTTP crudo para `symphonia`/`rodio`.
- **Patrón obligatorio (Buffer Progresivo en Disco):** Al pedir reproducir una pista remota, `audio-engine` descarga progresivamente el archivo hacia una caché temporal local en disco mientras el decodificador lee de ese archivo conforme avanza. Esto garantiza *seeking* instantáneo, tolerancia a micro-cortes y baja complejidad.
- El hilo de decodificación/audio (`cpal`) nunca debe bloquear el runtime async de `tokio`; comunicarse mediante canales (`crossbeam-channel` o `tokio::sync::mpsc`).

### 4.4. Contenedor `slskd`
- Corre en modo pasivo (`SLSKD_NO_PORT_FORWARDING` / sin puertos P2P abiertos en router).
- Sin compartir carpetas locales (uploads deshabilitados en el MVP).
- Usuario sin privilegios (`user: "1000:1000"` en Linux / permisos mínimos), con acceso montado **únicamente** a `./data/downloads`.

---

## 5. Esquema Base de SQLite (`sqlx` migrations)

Activar `PRAGMA journal_mode = WAL;` y `PRAGMA foreign_keys = ON;` al conectar.

- `users (id, username, password_hash, created_at)`
- `artists (id, name UNIQUE)`
- `albums (id, artist_id, title, year, cover_path)`
- `tracks (id, album_id, artist_id, title, track_number, duration_secs, sample_rate, bit_depth, file_path UNIQUE, file_size, play_count, last_played_at, created_at)`
- `playlists (id, user_id, name, is_shared, created_at)`
- `playlist_tracks (playlist_id, track_id, position, added_at)`
- `favorites (user_id, track_id, created_at)`

---

## 6. Contratos de API REST (`server`)

Todos los DTOs de request/response viven en `crates/shared`.

- `GET /health` — Estado del servidor y conexión a SQLite/`slskd`.
- `POST /api/auth/login` — Devuelve JWT (activado en Fase 3; en Fases 1-2 se permite modo single-user local por `DEV_NO_AUTH=true` solo en `127.0.0.1`).
- `GET /api/tracks` | `GET /api/albums` | `GET /api/search?q=...` — Catálogo local.
- `GET /api/covers/:album_id` — Sirve carátula `.webp` con `Cache-Control`.
- `GET /api/stream/:track_id` — Streaming FLAC (`206`) o `?format=opus&start=N`.
- `POST /api/library/scan` — Escaneo manual de `MUSIC_DIR`.
- `POST /api/remote/search` — Busca resultados `.flac` en `slskd`.
- `POST /api/remote/download` — Encola descarga en `slskd`.
- `GET /api/remote/events` — SSE con progreso de descargas y aviso cuando una pista pasa cuarentena y está lista para sonar.
- `CRUD /api/playlists` y `POST/DELETE /api/favorites/:track_id` (Fase 3).

---

## 7. Fases de Desarrollo (Local-First con Verificación Estricta)

**Regla para el agente:** Ejecuta UNA fase a la vez. No inicies la siguiente fase hasta que todos los puntos de **Verificación (DoD)** de la fase actual hayan sido comprobados y pasen en verde.

### Fase 0 — Setup Local y Esqueleto del Workspace
- **Objetivo:** Repositorio compilando en local y `slskd` funcionando en Docker local.
- **Entregables:**
  1. `Cargo.toml` raíz + crates vacíos `shared`, `server`, `audio-engine`.
  2. `.env.example`, `.gitignore` (ignorando `/data` y `.env`) y estructura de carpetas `./data/{downloads,music,covers}`.
  3. `docker/docker-compose.local.yml` con `slskd` aislado apuntando solo a `./data/downloads`.
- **Verificación (DoD):**
  - `cargo check --workspace` pasa sin errores ni warnings.
  - `docker compose -f docker/docker-compose.local.yml up -d` levanta `slskd` y responde en `http://localhost:5030`.

### Fase 1 — PRIMER HITO ESCUCHABLE: Core Local + Reproducción FLAC
> **Hito de usuario:** Al terminar esta fase ya pones 2-3 archivos `.flac` en `./data/music` y **escuchas música desde tu servidor Rust en tu PC**.
- **Objetivo:** Validar el núcleo de base de datos, streaming `206` y reproducción real cuanto antes.
- **Entregables:**
  1. Migraciones SQLite (`artists`, `albums`, `tracks`) y escáner con `lofty` + extracción de carátulas `.webp`.
  2. Endpoints `GET /api/tracks`, `GET /api/albums`, `GET /api/covers/:id` y `GET /api/stream/:id` con soporte **HTTP `206 Partial Content`**.
  3. Implementación inicial de `audio-engine` (buffer progresivo en disco + reproducción `symphonia`/`rodio` + `cpal` + comandos `play`, `pause`, `seek`, `stop`) junto con un binario CLI de prueba (`cargo run -p audio-engine --example cli_player`) o vista mínima de prueba.
- **Verificación (DoD):**
  - `curl -I -H "Range: bytes=0-1023" http://localhost:3000/api/stream/1` responde `206 Partial Content`.
  - Test unitario verifica cálculo exacto de rangos HTTP (inicio, medio, fin, rango inválido `416`).
  - **Prueba auditiva real:** El usuario reproduce un FLAC completo desde `localhost:3000` usando `audio-engine` y puede pausar y adelantar al minuto 1:30 sin cortes.

### Fase 2 — MVP LOCAL COMPLETO: Cuarentena + `slskd` + App de Escritorio (Tauri v2)
> **Hito de usuario:** Experiencia tipo Spotify/Feishin completa en PC: buscas cualquier tema, se descarga en FLAC con seguridad y lo escuchas en tu propia app.
- **Objetivo:** Cerrar el bucle completo de búsqueda remota, descarga segura e interfaz de escritorio.
- **Entregables:**
  1. Pipeline completo de cuarentena (`/downloads` -> validación `fLaC` + sanitización WebP -> `/music`) con tests automáticos para archivos corruptos, extensiones prohibidas y *path traversal*.
  2. Integración en `server` con la API REST de `slskd` (`/api/remote/search`, `/api/remote/download`, SSE `/api/remote/events`) disparando cuarentena automática al completar descarga.
  3. App **Tauri v2** (`apps/desktop`) con UI inspirada en Feishin:
     - Sidebar (Biblioteca, Álbumes, Descargas).
     - Lista virtualizada de pistas y buscador unificado (*Mi Biblioteca* / *Buscar FLAC en red*).
     - Barra de reproducción persistente conectada a `audio-engine` por comandos Tauri + teclas multimedia con `souvlaki`.
- **Verificación (DoD):**
  - Test de seguridad: un `.txt` renombrado a `fake.flac` y un `.exe` en `./data/downloads` son rechazados y eliminados; `/music` permanece intacto.
  - Flujo E2E en la app Tauri: buscar un tema inexistente -> descargarlo -> ver progreso -> darle Play al terminar -> controlar pausa/siguiente con las teclas físicas del teclado con la ventana minimizada.

### Fase 3 — Multiusuario, Transcodificación Opus y Acceso en Casa (LAN / Tailscale)
> **Hito de usuario:** Dos cuentas separadas (tú y tu pareja) con playlists independientes y streaming optimizado para datos móviles listo para consumir desde el celular.
- **Objetivo:** Preparar el backend para múltiples clientes y redes móviles.
- **Entregables:**
  1. Autenticación real (Argon2 + JWT) y endpoints CRUD de playlists y favoritos aislados por `user_id` (con flag `is_shared`).
  2. Endpoint `/api/stream/:id?format=opus&start=N` con `ffmpeg` y `kill_on_drop(true)`.
  3. Login y selector de playlists en la app de escritorio Tauri.
  4. Prueba de acceso desde el celular vía LAN o Tailscale apuntando a la PC local.
- **Verificación (DoD):**
  - Los favoritos y playlists del Usuario A no son visibles para el Usuario B salvo si `is_shared = true`.
  - Al pedir `?format=opus&start=60` y cortar la conexión con `Ctrl+C`, no queda ningún proceso `ffmpeg` activo en el sistema.

### Fase 4 — App Móvil y Modo Offline (Expo / React Native)
> **Hito de usuario:** Reemplazo total de Spotify en ambos celulares dentro y fuera de casa.
- **Entregables:**
  1. App en `apps/mobile` con login, navegación de biblioteca/playlists y buscador remoto.
  2. Reproducción en segundo plano y controles Bluetooth/pantalla bloqueada con `react-native-track-player`.
  3. Calidad adaptativa automática (FLAC en Wi-Fi, Opus 192 kbps en datos móviles).
  4. Descargas offline reales con `expo-file-system`.
- **Verificación (DoD):**
  - Descargar una playlist, activar Modo Avión y reproducir 3 canciones seguidas con la pantalla bloqueada.

### Fase 5 — Migración a la Nube 24/7 (Oracle Cloud ARM64 + Operación)
> **Hito de usuario:** Apagar la PC y mantener la música disponible 24/7 a $0/mes.
- **Entregables:**
  1. Dockerfile / build `linux/arm64` para `server` y `docker-compose.prod.yml` (`server` + `slskd`).
  2. Despliegue en Oracle Cloud (`VM.Standard.A1.Flex`, cuenta PAYG con alerta $0) accesible exclusivamente por Tailscale.
  3. Backup diario automatizado y cifrado de `db.sqlite` (`VACUUM INTO`) a Object Storage + limpieza LRU al superar 85% de disco.
- **Verificación (DoD):**
  - Restaurar `db.sqlite` desde backup en entorno de prueba conservando usuarios y playlists.
  - Apps de PC y celular apuntando a la IP Tailscale del VPS funcionando con la PC local apagada.

---

## 8. Estándares de Código y Flujo del Agente

1. **Calidad Rust:**
   - Usar `thiserror` para errores tipados en librerías (`shared`, `audio-engine`) y respuestas HTTP estructuradas en `server`.
   - Prohibido `.unwrap()` o `.expect()` fuera de tests.
   - Logging estructurado con `tracing` (nunca `println!` en `server`).
   - Ejecutar `cargo fmt --check`, `cargo clippy --workspace -- -D warnings` y `cargo test --workspace` antes de dar por cerrada una tarea.
2. **Commits y cambios pequeños:**
   - Hacer cambios incrementales y enfocarse solo en la tarea activa de `ROADMAP.md`.
   - No introducir dependencias pesadas sin justificar por qué las existentes no bastan.
   - Al cerrar cada fase, actualizar `ROADMAP.md` y sugerir un tag Git (`v0.0.1-setup`, `v0.1.0-first-play`, `v0.2.0-local-mvp`, etc.).
3. **Verificación obligatoria:**
   - Siempre escribir tests automatizados para: validación de cuarentena (`fLaC` magic bytes, path traversal), parser de cabeceras `Range` (`206`/`416`) y aislamiento de usuarios en SQLite.