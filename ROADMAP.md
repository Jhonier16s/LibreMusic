# LibreMusic — Windows local

Completar las verificaciones de cada fase antes de iniciar la siguiente.
Sin arranque automático, cuentas remotas, Tailscale, móvil ni nube.

## 0 · Entorno
- [x] Workspace Rust y validaciones de calidad.
- [x] slskd local sin conexión P2P, sin privilegios y con acceso solo a descargas.
- [x] Verificar HTTP en localhost:5030.

## 1 · Primera escucha
- [x] SQLite WAL, catálogo FLAC, escaneo y carátulas WebP.
- [x] API local y streaming por rangos; pruebas 206/416.
- [x] Motor nativo con caché progresiva en disco y reproductor CLI.
- [x] Prueba integrada con FLAC sintético en localhost:3000 (`.\scripts\first_play.ps1`).
- [x] Prueba humana confirmada con «Orillas de luz»: escucha completa, pausa y salto a 1:30.

## 2 · Escritorio
- [x] A. Cuarentena Windows, pruebas de seguridad, cliente slskd y progreso SSE.
- [x] A. Recorrido Tauri con servidor local y simulador slskd (`scripts/verify_remote.ps1`).
- [ ] A. Validar búsqueda y descarga autorizada con sesión y par reales de Soulseek.
- [x] B. Tauri v2: biblioteca local virtualizada, álbumes, artistas y búsqueda.
- [x] B. Descargas y búsqueda remota tras verificar la cuarentena.
- [x] C. Cola de reproducción, controles persistentes, repetición y aleatorio.
- [x] C. Edición y persistencia local de la cola.
- [ ] C. Teclas multimedia.
- [x] D. Favoritos en el perfil local de escritorio.
- [x] D. Playlists locales: crear, renombrar, ordenar, reproducir y eliminar.
- [ ] E. Instalador Windows y prueba real de descarga autorizada y reproducción con la ventana minimizada.
