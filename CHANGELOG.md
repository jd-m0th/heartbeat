# Changelog

Cambios notables del proyecto Heartbeat. Formato inspirado en
[Keep a Changelog](https://keepachangelog.com/es-ES/1.1.0/); las entradas se
agrupan por fecha. Auditoría de referencia de esta ronda: `security_audit.md`.

## Sesión — 2026-12-17 · changelog_summary: modelo Qwen4-35B-A3B-abliterated-Mix-31G

- `changelog_summary.py`: el modelo por defecto pasa de
  `unsloth/Qwen4-35B-A3B-GGUF` a **`Qwen4-35B-A3B-abliterated-Mix-31G`**
  (GGUF local en `~/Descargas`, ya cargado en Unsloth Studio). Actualizado
  también en el manifest (default/placeholder) y en la configuración de la
  tarea programada. README al día. Verificado con `--dry-run` de punta a
  punta: resumen generado correctamente con el nuevo modelo.

## Sesión — 2026-12-17 · Digest: diagnóstico del clima

- `daily_digest.py`: el fallo del clima ya no se traga en silencio — el
  aviso del correo (y stderr) incluyen el motivo (`⚠ Clima no disponible
  (TypeError: ...)` en vez del ⚠ genérico). Det tras un digest de las
  06:00 con clima vacío sin rastro del error.

## Sesión — 2026-12-16 · Digest y changelog_summary: fuentes, clima y carga automática

- `changelog_summary.py`: si el modelo está descargado pero **no cargado**
  en Unsloth Studio, el script lo carga él mismo vía `POST /v1/load`
  (`use_saved_settings`, timeout 900 s) y re-verifica vía `/v1/models`
  antes de pedir el resumen — antes esto terminaba en un HTTP 400 críptico.
  Si Studio responde 409 (generación en curso), reintenta hasta 30 veces
  cada 60 s antes de fallar. Nuevo flag `--no-auto-load` (solo CLI) para
  el comportamiento anterior (fallar con mensaje claro). Probado en frío:
  carga 46 s + resumen 18 s.

## Sesión — 2026-12-16 · Digest: nuevas fuentes de titulares

- `scripts/daily_digest.py`: la lista `FEEDS` pasa de 6 medios españoles de
  portada (El País, El Mundo, La Vanguardia, ABC, El Correo, La Verdad) a
  4 seleccionados: **El País** (ES), **BBC Mundo** (internacional),
  **Ars Technica** (tecnología) y **Krebs on Security** (ciberseguridad).
  Manifest y README actualizados.
- `daily_digest.py`: `--n` (titulares por medio) sube de 2 a **5** por
  defecto (script y manifest).
- `daily_digest.py` (clima): `forecast_days` 1 → **5**; las franjas de 3 h
  ya no se quedan vacías por la noche — las de mañana/luego llevan
  etiqueta («mañana 06:00», «vie 09:00»); la «prob. máx. de lluvia» pasa a
  calcularse sobre las **próximas 24 h**. README actualizado.
- `daily_digest.py` (clima): la tabla HTML lleva ahora el título
  «Pronóstico — ciudad» (antes solo el texto plano indicaba la ciudad).

## Sesión — 2026-12-16 · Refactor: `changelog_summary.py` pasa de Ollama a Unsloth Studio

- `scripts/changelog_summary.py`: el resumen del CHANGELOG ya no usa Ollama
  sino la API local de **Unsloth Studio** (compatible con OpenAI):
  `GET /v1/models` (comprobación de modelo, error claro si la key es
  401) y `POST /v1/chat/completions` (temperature 0.3, max_tokens 2048).
  Solo stdlib (urllib, sin SDK `openai`, que requeriría pip).
- Defaults nuevos: modelo `unsloth/Qwen4-35B-A3B-GGUF`, base URL
  `http://127.0.0.1:8888/v1`. La API key se lee de `UNSLOTH_API_KEY` o del
  fichero `config/unsloth_api_key` (gitignored); sin key, exit 1 con
  mensaje claro (nunca se imprime la key).
- `scripts/changelog_summary.manifest.json`: label/descripción/defaults
  actualizados a Unsloth Studio.
- `README.md`: sección del script actualizada.

## Sesión — 2026-12-16 · Distribución sin compilar: Releases + binario autocontenido

- Nuevo script `log_backup_mail.py` (pestaña Tareas): envía los logs como adjuntos gzip vía `/api/smtp/send` (ahora con `attachments`, multipart/mixed, límite 30 MB por ruta) y, si el envío es correcto, trunca en sitio el log activo (`heartbeat.log`, abierto en O_APPEND: el servidor no se detiene) o borra el resto. `hb_mail.py` acepta `attachments`/`--attach`.
- Salvaguarda de adjuntos: `/api/smtp/send` responde `attachments_sent: N` y `hb_mail.send_mail` exige que coincida con lo enviado antes de dar el correo por bueno (un servidor con binario viejo ignoraba `attachments` en silencio y devolvía success sin adjuntar nada; con este guard, `log_backup_mail.py` ya no borra nadalocal si el servidor no confirma los adjuntos).

- `bin/heartbeatctl` (nuevo, portable): arrancar/parar/restart/status/logs/
  open/build el servidor sin depender de funciones del `.bashrc` ni rutas
  fijas; detecta el binario (`$HEARTBEAT_BIN` → `target/release` →
  `target/debug` → PATH) y usa `logs/heartbeat.{log,pid}` relativos al repo.
  Se adjunta también a cada GitHub Release (instalable a `~/.local/bin`).
- `README.md`, secciones 2 y 3: `heartbeatctl` pasa a ser el metodo
  recomendado en cualquier maquina; las funciones `init/stop/open-heartbeat`
  del `.bashrc` quedan documentadas como convenience SOLO de esta maquina
  (desarrollo); nueva sección «Instalar a PATH».
- `.github/workflows/release.yml`: la Release incluye ahora `heartbeatctl`
  además de los tres ejecutables.

- `src/main.rs`: el dashboard se sirve ahora con `include_str!("dashboard.html")`
  (embeber en tiempo de compilación) en vez de leerlo de disco; el binario
  queda autocontenido y no necesita `src/` junto al ejecutable.
- `.github/workflows/release.yml` (nuevo): al empujar un tag `v*` compila
  en Linux/Windows/macOS (con caché de cargo) y crea una GitHub Release con
  los tres ejecutables adjuntos.
- `README.md`: sección «Binarios precompilados (GitHub Releases)» con los
  pasos de descarga/ejecución y el requisito de glibc >= 2.39 para Linux.

## Sesión — 2026-12-16 · Portabilidad: compilación en otra máquina

- `src/pipeline.rs`: el script embebido de YouTube ya no tiene como último
  recurso la ruta fija `/home/josedz/heartbeat`; ahora usa `os.getcwd()`.
  (En la práctica el root se inyecta siempre vía `HEARTBEAT_PROJECT_ROOT`,
  pero la ruta local hardcodeada era un riesgo latente al clonar en otro
  equipo.)
- `rust-toolchain.toml`: fija el canal `stable` para que rustup seleccione
  e instale la toolchain correcta automáticamente en cualquier máquina.
- `README.md`, sección 1: nueva «Compilar en otra maquina (requisitos)» —
  rustup, `build-essential`/`pkg-config`/`libssl-dev` en Linux (openssl del
  sistema para `native-tls`; en Windows/macOS no hace falta), red solo en el
  primer build (`Cargo.lock` versiona deps exactas) y arranque en limpio
  (token de API autogenerado, `config/` fuera del repo).
- Verificado: `cargo check` en verde tras el cambio de `pipeline.rs`.

## Sesión — 2026-12-16 · Script nuevo: `changelog_summary.py` (CHANGELOG → correo con Ollama)

Nuevo script de producto `scripts/changelog_summary.py` (+ manifiesto para
la pestaña Tareas; sin cambios de backend):

- Resume el `CHANGELOG.md` del proyecto con **IA local (Ollama)** y envía
  el resumen por correo: toma las N secciones `##` más recientes (def. 5),
  las pasa a `/api/chat` del servidor Ollama (def. `http://localhost:11434`,
  modelo def. `ornith-1.5:9b`, temperatura 0.3) y lo envía vía `hb_mail`
  (multipart/alternative: HTML con viñetas + texto plano de respaldo).
- Solo biblioteca estándar (`urllib` para hablar con Ollama; sin pip).
  Comprueba que el modelo existe en `/api/tags` antes de generar (fallo
  claro con la lista de disponibles) y manda `keep_alive: 10m` para que
  las ejecuciones seguidas no paguen la carga en frío del modelo.
- Params de Tareas (manifest): `to` (desplegable de la libreta; admite
  nombre o correo, varios separados por ',' o ';', máx. 20 — misma
  resolución que `rss_watch.py`), `model`, `url`, `entries` (integer 1-20,
  def. 5) y `config` (credencial SMTP). CLI extra (no en la UI): `--file`
  (otro changelog) y `--dry-run` (imprime el resumen sin enviar).
- **Comprobación de cambios del día**: antes de resumir verifica si algún
  encabezado `##` está fechado HOY; si no lo está, envía un correo corto
  «Sin cambios hoy en el CHANGELOG (última entrada: …)» **sin llamar a
  Ollama** (ahorro de 1-3 min de generación) y termina con exit 0.
- Contrato cumplido: exit 0 con una línea corta de resultado; fallos
  controlados (changelog ausente/vacío, Ollama inalcanzable, modelo
  inexistente, entries inválido, envío fallido) → exit 1 con detalle en
  stderr. Timeout de generación 600 s (carga en frío de un 9b ≈ 2-3 min).
- Verificado: dry-run con 1/3/5 entradas (resumen en español coherente),
  argparse exit 2 sin `--to`, errores claros de modelo/Ollama/entries,
  argv con espacios y comillas, y **envío real aceptado por Gmail** a un
  contacto de la libreta (`--to m0th`, 3 entradas).

## Sesión — 2026-12-15 · Script nuevo: `rss_watch.py` (RSS/Atom → correo)

Nuevo script de producto `scripts/rss_watch.py` (+ manifiesto para la
pestaña Tareas; sin cambios de backend — el descubrimiento de
`scripts/*.manifest.json` ya existía):

- Vigila fuentes **RSS 2.0 y Atom** (detección automática) y envía un
  correo **sólo cuando hay entradas nuevas**, vía hb_mail (HTML
  multipart con titulares hipervinculados + fallback de texto plano).
- Fuentes en `config/rss_watch.json` (se crea con 3 ejemplos la primera
  vez: Hackaday, Ars Technica, HN); gestión por CLI: `--list`,
  `--add-feed URL [--name X]` (nombre deducido del feed),
  `--remove-feed URL`, `--init`.
- Dedupe por guid/id/enlace con estado en `config/rss_watch_state.json`
  (máx. 400 ids por fuente, escritura atómica). La primera consulta de
  cada fuente la «siembra» sin enviar correo.
- `--dry-run` **no consume el estado** (vista previa repetible); una
  fuente caída se reporta como aviso y no bloquea a las demás (si todas
  fallan, exit 1).
- Params de Tareas (manifest): `to` (desplegable de la libreta de
  contactos; admite varios separados por ',' o ';', máx. 20), `n`
  (novedades máximas por fuente, def. 3), `config` (credencial SMTP) y
  `feeds` (campo «Añadir fuentes RSS/Atom» en el formulario de Tareas:
  URLs separadas por ',' o ';' que se agregan a la config antes de
  comprobar — las repetidas se ignoran, las no legibles se añaden con
  aviso; verificado que el servidor las expone sin reiniciar).
- **Contrato de scripts documentado** en `scripts/README.md`: cómo crear un
  `.py` (+ `<nombre>.manifest.json`) para que la UI pinte sus campos
  dinámicamente (escaneo automático de `scripts/`, sin reinicio): esquema
  del manifiesto, reglas de `params[].name` (`[a-z0-9_-]`, ≤30 chars;
  máx. 20 params y ≤200 chars por valor), tipos `text`/`url`/`email`/
  `number`/`integer`/`select`+`options_from:contacts`, CLI argv-safe
  `--nombre valor`, exit 0/≠0 con una línea corta de resultado, correo vía
  hb_mail o notificación de tarea, límites y checklist. El README de la
  raíz enlaza el contrato.
- **Refactor UI (genérico, vale para cualquier script nuevo)**: los params
  con `type` `url`/`email`/`number`/`integer` se pintan ahora como input
  nativo del navegador (validación automática de formato) en vez de texto
  plano; el resto sigue como texto. Sin cambios en el motor.
- `rss_watch.py --remove-feed` ahora limpia también la entrada de estado
  huérfana en `config/rss_watch_state.json` (antes quedaban listas `seen`
  de fuentes eliminadas). Verificado: borradas las 4 fuentes de desarrollo
  (Hackaday/Ars/HN/xkcd), queda solo la del usuario (AEMET) y un dry-run
  informa «Sin novedades en 1 fuente(s)».
- Solo biblioteca estándar. Pruebas en vivo: sembrado 3 fuentes, dry-run
  con novedades simuladas, **envío real aceptado por Gmail**, rerun
  idempotente («sin novedades») y tolerancia a un timeout de una fuente.

## Sesión — 2026-12-15 · UI: interfaz 100 % en español

Solo frontend (`src/dashboard.html`); sin cambios de backend ni de
formato de datos. La interfaz queda íntegramente en español (antes
había restos de inglés en pestañas, terminal, descargas y SMTP):

- Pestañas y cabeceras: «Heartbeat Dashboard»→«Panel de Heartbeat», «⬇
  Downloads»→«⬇ Descargas», «✉ Email»→«✉ Correo», «YouTube
  Downloader»→«Descargador de YouTube».
- Terminal: bienvenida, botón «Ejecutar», «Ejecutando...», «[Código de
  salida: N]», errores de conexión en español.
- Descargas: «▶ Descargar ahora», «⏱ Programar descarga», «📋 Ver tareas
  programadas» y todos los mensajes de resultado/estado («ID de
  tarea», «Activa», «Desactivar/Activar», etc.).
- Correo SMTP: cabecera, placeholders («Usuario / correo de origen»,
  «Contraseña / clave de aplicación»), aviso STARTTLS traducido,
  «✓ Verificar y guardar», «✉ Enviar prueba», «Verificando...», «Fallo».
- Tareas: «salida N» en historial, «(una vez)» en completadas,
  «⏭sin recuperación» para tareas sin catch-up.
- Heartbeat: contador «ciclo N», mensajes de intervalo en español.

Solo cambian las cadenas visibles para el usuario; identificadores
internos (`switchTab('email')`, ids CSS/JS) se mantienen intactos.
Verificado en
vivo con petición autenticada a `/dashboard`: 0 literales en inglés
restantes.

## Sesión — 2026-12-15 · Seguridad: ronda 5 cybersec (cierre)

Auditoría de TODO el proyecto (detalle y verificación en vivo en
`security_audit.md`, sección «ronda 5»; probe `logs/aud5_probe.py`
13/13 PASS). Sin cambios de formato de datos.

- **S1 (MEDIUM)**: `/dashboard` ya NO incrusta el token API en cargas
  anónimas — solo se inyecta si la petición trae un `X-API-Token`
  válido; la página lo pide una vez por sesión (`sessionStorage`) y lo
  descarta si el servidor responde 401.
- **S2**: las tareas de tipo `command` quedan registradas en
  `logs/shell_audit.log` con `"src": "task:<id>"` (la API usa
  `"src": "api"`); `audit_shell` acepta `source`.
- **S3**: cabeceras de seguridad en todas las respuestas: `nosniff`,
  `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer` y CSP ceñida.
- **D1**: `cargo audit` — `cargo update` sube `serde_json` a 1.0.157
  (resuelve 3 advisories); quedan 2 aceptados (`cookie`
  RUSTSEC-2026-0594 y `h2` RUSTSEC-2026-0258, clavados por actix-web
  4.23.1 e inaccesibles: sin fork/cookies y sin HTTP/2) — pasada
  limpia con `--ignore` de esos dos.
- **P1**: `config/contacts.json` y `config/events.json` se crean y
  guardan ahora 0600 (tmp con permisos antes del rename).
- Operativa: `logs/heartbeat.pid` con el PID del servidor reiniciado
  con el binario corregido (evita la instancia huérfana que ocupaba
  el puerto); `logs/aud5_probe.py` corregido (esquema real de
  `schedule`, extracción de `data.task_id`, traversal acepta 405).

## Sesión — 2026-12-15 · Cambiado: auditoría de robustez y limpieza (0 warnings)

Ronda de revisión completa del proyecto (robustez, simpleza, APIs deprecadas).
Sin cambios de comportamiento ni de formato de datos; todo lo existente
carga igual.

- **Deprecados corregidos**: `Nonce::from_slice` → `Nonce::try_from`
  (`seal_secret`/`open_secret` en `smtp.rs`, el resto del API aes-gcm/aead
  0.6 lo marca deprecated).
- **Escrituras atómicas** (tmp + rename, el patrón que ya usaban
  contacts/events/heartbeat/smtp): ahora también `TaskStore::save`,
  `set_enabled` y `patch_json` (`tasks.rs`) y la subida de cookies de
  YouTube (`main.rs`). Un crash a mitad de escritura ya no puede dejar
  corrupto un `config/task_*.json` ni el `cookies.txt`.
- **Limpieza de warnings**: `cargo build` y `cargo test` sin ningún aviso
  (atributo `#[test]` duplicado en un test de SMTP, `mut` innecesario,
  `format!` inútil, `== false`, borrow innecesario) y `cargo clippy
  --all-targets` en 0 avisos: `is_multiple_of`/`div_ceil`/`contains`
  en vez de aritmética manual, `split([',', ';'])`, `Default` para
  `ActionLog`, type alias `ValidatedFields` en `events.rs` y `allow`s
  justificados en `send_smtp_email`/`add_verified_config` (demasiados
  argumentos).
- `#[allow(dead_code)]` obsoleto retirado de `extract_video_id`
  (`pipeline.rs`): sí se usa (`create_schedule`/`create_mp3_schedule`).
- **Verificado**: 52 tests en verde, scripts Python sin DeprecationWarnings
  (Python 3.13), servidor reiniciado con el binario nuevo y la tarea
  «daily_digest 06:00» intacta.

## Sesión — 2026-12-15 · Agregado: hora fija para tareas cíclicas (p. ej. digest a las 06:00)

- **UI (pestaña Tareas)**: en modo Cíclica aparece un campo opcional
  «a las HH:MM». Al crear la tarea, el navegador calcula la próxima
  ocurrencia de esa hora (`first_due_ms`, epoch-ms en la tz del usuario) y
  la envía junto con `at`.
- **API** (`POST /api/tasks`): `schedule` admite `at` ("HH:MM", validado
  00:00–23:59) y `first_due_ms` (deben ir juntos; solo en modo `interval`;
  debe ser futuro). El servidor **no hace tz-math**: desplaza el ancla
  (`created_at = first_due − periodo`) para que `interval_next_due_ms`
  caiga siempre en esa hora y mantenga la fase pase lo que pase.
- **Identidad**: `at` forma parte del `sched_key` — la misma tarea con
  distinta hora coexisten; recrearla con la misma hora la actualiza in situ.
  Sin `at`, el id y el comportamiento son idénticos a antes (legacy intacto).
- **Semántica semanal**: el día de la semana queda fijado por el primer
  disparo (la UI lo avisa en el tooltip del campo).
- `PipelineTask.at` (`serde(default)`) es solo display/identidad: los
  `config/task_*.json` antiguos cargan sin cambios.
- 3 tests nuevos (ancla/fase, identidad por hora, validaciones) + E2E:
  creada la tarea real «daily_digest.py a las 06:00» (primer disparo
  16/12 06:00); `at` inválido → 400.

## Sesión — 2026-12-15 · Agregado: el digest incluye las tareas pendientes de hoy + clima en tabla

- **`scripts/daily_digest.py`**:
  - **📋 Tareas del día**: la sección «Agenda de hoy» suma ahora las one-shots
    (`timer`/`datetime`) de `config/task_*.json` con `enabled` y **sin
    `completed`**, con su hora (`⏱ 13:42 🐍 hb_mail.py — Test`); se leen los
    JSON directamente (el digest no depende de que el servidor esté arriba).
    Antes solo salían eventos de `events.json` y se perdían tareas como el
    correo programado de la prueba de las 13:42.
  - **Clima en `<table>`**: se elimina el bloque monoespaciado (que en los
    clientes de correo se veía como «texto citado») y se sustituye por una
    tabla con celdas (hora, temp, 💧 lluvia); el resumen (prob. máx.,
    amanecer/atardecer) viaja como **fila pie dentro de la misma tabla** —
    un `<div>` suelto tras `</table>` también lo renderizaban como cita.
  - **Resiliencia**: `_get_json`/`_get_text` reintentan una vez (1,5 s) ante
    errores transitorios de red — Open-Meteo falló una vez y el digest salió
    con «⚠ Clima no disponible» pese a que el API respondía.
- Verificado: tarea temporal de prueba visible en la agenda (`⏱ 23:30 💻`),
  clima con tabla, envío real multipart a la bandeja.

## Sesión — 2026-12-15 · Agregado: correos en HTML (multipart/alternative) — `daily_digest.py` ahora envía titulares hipervinculados

- **`src/smtp.rs`**: nuevo `build_multipart_message()` (RFC 2045/5322:
  `multipart/alternative` con parte `text/plain` de respaldo + parte
  `text/html`, ambas base64 con salto de línea ≤76 cols; sin dependencias
  externas — base64 propio con 2 pruebas unitarias) y `send_smtp_email()`
  acepta `html: Option<&str>` (None → mensaje texto plano de siempre).
- **API**: `POST /api/smtp/send` acepta el campo opcional `html` (≤1 MB,
  mismo límite que body). Sin `html` el comportamiento es idéntico al anterior.
- **`scripts/hb_mail.py`**: `send_mail(..., html=None)` y CLI `--html-file`.
- **`scripts/daily_digest.py`**: los feeds RSS/Atom ahora extraen también el
  `<link>` de cada noticia; el digest se envía en HTML con estilos en línea
  (cabecera, secciones, titulares como `<a href>` clicableles, clima en
  bloque monoespaciado) y la versión texto plano anterior como fallback.
  Verificado: 50/50 pruebas cargo + envío real multipart a la bandeja.

## Sesión — 2026-12-15 · Agregado: primer script "de producto" — `daily_digest.py` (digest diario por correo) + params `select` en manifests

- **`scripts/daily_digest.py`** (+ manifest): digest personal por correo —
  saludo personalizado con el nombre resuelto desde la libreta de contactos,
  agenda de hoy (recordatorios 🟠 y cumpleaños 🎂 de `config/events.json`, solo
  si hay algo), titulares de 6 medios RSS (El País, El Mundo, La Vanguardia,
  ABC, El Correo, La Verdad; dedupe entre medios, 1-5 por medio), precio
  BTC/ETH en EUR con variación 24h (CoinGecko) y clima del día (Open-Meteo:
  geocodificación, horas restantes cada 3h, prob. máx. de lluvia, amanecer y
  atardecer). Solo biblioteca estándar; cada sección es tolerante a fallos
  (⚠ si una fuente cae, el resto sale); el envío usa `hb_mail.py` (credencial
  SMTP guardada). Params: `--to` (correo o nombre de la libreta), `--city`,
  `--n`, `--config`; `--dry-run` imprime sin enviar. Verificado en vivo:
  dry-run con agenda de prueba + envío real a la bandeja del usuario.
- **Dashboard**: los manifests de script pueden declarar params
  `{"type":"select","options_from":"contacts"}` → el formulario de tareas
  pinta un desplegable con la libreta de contactos (valor = email) en vez de
  un campo de texto libre (usado por el digest para elegir destinatario).

## Sesión — 2026-12-15 · Agregado: recordatorios y cumpleaños en el calendario (`/api/events`)

- **Nuevo módulo `src/events.rs`** (lógica pura, 6 pruebas unitarias): validación
  de eventos, algoritmo civil de fechas sin dependencias, ocurrencias anuales de
  cumpleaños (hora local opcional; 29-feb se salta años no bisiestos) y detección
  de vencidos con catch-up tras apagón + guarda anti-duplicado (`last_notified_ms`).
- **API `/api/events`** (token X-API-Token): `GET` lista, `POST` crea (recordatorio
  una vez con `run_at_ms` futuro; cumpleaños recursivo con `month/day` y `time_hhmm`
  opcional; par notify_config_id+notify_to verificado contra credenciales guardadas
  y la libreta de contactos; máx 500) y `DELETE /api/events/<id>`. Persistencia
  atómica en `config/events.json` (tmp+fsync+rename).
- **Scheduler**: cada tick evalúa `notify_due_events()` antes que las tareas —
  envía el correo del recordatorio/cumple vencido con las credenciales guardadas
  (mismo patrón secrets que `notify_task_by_email`), anota el action log y marca
  la ocurrencia como avisada. Un evento sin correo solo se muestra en el calendario.
- **Dashboard (pestaña 📅 Calendario)**: además de las tareas existentes muestra
  🔔 recordatorios y 🎂 cumpleaños (el 29-feb solo en años bisiestos), con botón
  «➕ recordatorio/cumple» (título, fecha o mes/día + hora, notas, aviso por correo
  con credenciales y contactos guardados), lista de eventos con estado «avisado ✓»
  y 🗑 para borrar.
- Probe en vivo `logs/probe_events.py`: 14/14 PASS (API, validaciones 400,
  persistencia, borrado y 404).

## Sesión — 2026-12-15 · Agregado: libreta de contactos (destinatarios guardados, multiselección) + helper `hb_mail.py` para scripts

- **Libreta de contactos** (`config/contacts.json`, metadatos en claro, carga
  best-effort, guardado atómico tmp+fsync+rename): API `GET/POST /api/contacts`
  y `DELETE /api/contacts/<email>` (token X-API-Token; validación de email,
  nombre 1–100 chars, email único case-insensitive, máx 200).
- **Multi-destinatario real**: `validate_recipient_list()` (dedup
  case-insensitive, máx 20, cada dirección revalidada contra inyección); `send_smtp_email()`
  emite un RCPT TO por destinatario (un solo mensaje); las tareas aceptan
  `notify_to` en lista (se normaliza con ','; JSON antiguos siguen cargando);
  `/api/smtp/send` también acepta listas.
- Dashboard: sección «📇 Contactos guardados» en la pestaña Email (añadir/
  eliminar con 🗑) y el campo «Para» del formulario de tareas pasa a ser un
  **desplegable multiselección** rellenado desde la libreta; la tabla y el
  calendario muestran `primero@x (+N)`.
- **`scripts/hb_mail.py`** (nuevo): cualquier script .py puede enviar correos
  con las credenciales SMTP guardadas SIN ver la contraseña — hace POST al
  API local `/api/smtp/send` (el servidor descifra el password desde
  `config/smtp_secrets.enc`). Úsase como biblioteca (`send_mail(to, subject,
  body)`) o como CLI (`--to/--subject/--body/--config`); `--config` opcional
  elige la primera credencial con contraseña. Probado en vivo: envío real ✓.
- Verificación: 35/35 pruebas unitarias (3 nuevas: listas de destinatarios,
  validación de contactos, normalización de listas en `build_task`) + envío
  real de prueba por `hb_mail.py`.

## Sesión — 2026-12-15 · Cambiado: fase anclada en la creación + política de catch-up de tareas

- **Fase anclada** (`interval_next_due_ms`): el próximo disparo de una tarea
  cíclica pasa a ser la primera ocurrencia de `created_at_ms + n*periodo`
  estrictamente posterior a la última ejecución (antes: `last_run + periodo`,
  que desplazaba la fase en cada ejecución tardía). Una tarea diaria creada a
  las 09:00 sigue a las 09:00 aunque el servidor haya estado detenido o se
  pulse «▶ ejecutar ahora» a mitad de ciclo.
- **Política de recuperación `catch_up`** (nuevo campo opcional en la tarea y
  en `schedule` del POST /api/tasks, default `true`): si un hueco vence con
  más de 5 min de retraso (`CATCH_UP_GRACE_MS`; la latencia normal del
  scheduler es ≤5 s), con `true` se ejecuta una vez al reanudar
  (comportamiento anterior); con `false` el scheduler consume el ciclo sin
  ejecutar y deja rastro («slot omitido…» en el historial de la tarea +
  action log «slot vencido sin catch-up, omitida»). Afecta a cíclicas y a
  one-shots. Los JSON antiguos sin el campo cargan con default true.
- Dashboard: checkbox «⏭ Ejecutar pendientes al reanudar» en el formulario de
  tareas y distintivo «⏭sin catch-up» en la columna Plan de la tabla.
- Verificación: 32/32 pruebas unitarias (3 nuevas: ancla de fase, detección de
  huecos perdidos con gracia, default de catch_up en JSON antiguos) + probe en
  vivo `logs/probe_catch_up.py` 12/12 PASS (hueco simulado de 10 min: la tarea
  con catch-up se ejecuta; con catch_up=false se omite y avanza de fase).

## Sesión — 2026-12-15 · Agregado: scripts de consola descubribles + notificación por correo de las tareas

- Dashboard: nueva pestaña **«📅 Calendario»** con vista mensual de las
  planificaciones (lee `/api/tasks` al abrirla): navegación ◀/▶/hoy, tareas
  **one-shot** (timer/datetime) en su día y hora (🟠), tareas **cíclicas**
  reproducidas con la misma fase que usa el motor —ancla en `created_at_ms`,
  primer disparo un periodo después— (🟢 diaria/semanal/custom ≥1 día); las
  **sub-diarias** (<1 día) se agrupan por día como «🔁×N» con recuento en vez
  de saturar la celda. Completadas/inactivas se muestran atenuadas. Al hacer
  clic en un día se lista el detalle (horas, tipo, objetivo, id, estado, ✉).
  Solo frontend; lógica de recurrencia verificada con node.

- **Historial de ejecuciones por tarea** (cíclicas y one-shot): cada ejecución
  (programada o «▶ ejecutar ahora») se persiste en el propio JSON de la tarea
  (`history[]`, máx. 50 entradas, más reciente primero: `ts_ms`, `exit_code`,
  mensaje ≤300 chars y origen `programada`/`manual`). Tareas JSON antiguas sin
  el campo siguen cargando (`#[serde(default)]`).
- Dashboard (pestaña Tareas): nuevo **desplegable «📋 Historial de ejecuciones»**
  que lista CADA ejecución más reciente primero (✓/✗ según exit code, fecha,
  tipo, objetivo, id y [programada]/[manual]; fallback al último resultado en
  tareas antiguas) y al elegir una muestra el detalle con la salida
  (verde exit 0 / rojo ≠0) y el mensaje completo. El botón ⏸/↺ para detener y
  reanudar tareas cíclicas ya existía (el scheduler ignora `enabled:false`).
- (Ronda anterior del día) Desplegable «📋 Resultado de tareas
  completadas / ejecutadas»: lista las tareas con ejecución registrada
  (más recientes primero, con fecha, tipo, objetivo, exit code y ✓ si son
  one-shot completadas) y al elegir una muestra el detalle: tarea, tipo,
  estado, objetivo, fecha de ejecución, salida (verde exit 0 / rojo ≠0) y el
  mensaje de resultado completo. Se refresca con «⟳ Refrescar» y tras cada
  «▶ Ejecutar ahora» (usa los campos ya persistidos `last_run_ms` /
  `last_exit_code` / `last_result`; sin cambios de backend).

Extensión del motor genérico de tareas (entrada anterior del mismo día) con el
flujo acordado 2026-12-15: elegir un script de una lista, comandos de terminal
campos dinámicos y aviso por correo usando credenciales SMTP ya guardadas.

### Agregado
- `scripts/` (nuevo directorio): scripts de consola descubribles. Cada `.py`
  puede traer un hermano `<nombre>.manifest.json` con `{label, description,
  params:[{name,label,type,required,…}]}` que define los campos del formulario.
  **Primer script**: `check_website.py --url <url>` — verifica la conexión a un
  sitio web (HTTP 2xx/3xx → exit 0 + `sitio OK — HTTP nnn en N ms`; fallo →
  exit 1 + motivo). Solo biblioteca estándar.
- Kind nuevo **`command`**: comandos de terminal (`sh -c`, ≤500 chars) con el
  mismo contrato exit-code + mensaje corto.
- **Params dinámicos** por tarea script: `{"params":[{"name":"url",…}]}` → el
  motor los pasa argv-safe como `--nombre valor` (sin shell).
- `GET /api/tasks/scripts`: lista los scripts + manifiestos para el dropdown
  del dashboard.
- **Notificación por correo del resultado** (`notify_config_id` + `notify_to`):
  la credencial debe ser UNA ya guardada en `/api/smtp/configs` (id
  inexistente → 400 al crear; `notify_to` sin credencial → 400). El password se
  descifra desde el store cifrado al enviar y nunca se copia a la tarea. Se
  dispara tras cada ejecución programada y tras «▶ ejecutar ahora»; best-effort
  (un fallo de envío no cambia el resultado, solo queda en el action log).
- Dashboard (pestaña Tareas): opción «🖥 Comando de terminal»; el kind script
  ahora usa un **dropdown de scripts** con **campos del manifiesto pintados
  dinámicamente**; sección «✉ Notificar por correo» con **dropdown de
  credenciales guardadas** + destinatario.

### Verificado
- `cargo test` 28/28 en verde (nuevas unitarias: kind command, validación de
  params y de notificación, identidad del seed incluyendo los nuevos campos).
- Probe en vivo `logs/probe_notify.py` (build release, servidor real): **PASS**
  — `/api/tasks/scripts` lista `check_website` con su manifiesto; credencial
  SMTP inexistente → 400; `notify_to` sin credencial → 400; tarea `command`
  creada + ejecutada (`hola-desde-comando`); tarea script con params creada +
  ejecutada (`sitio OK — HTTP 200 en 33 ms`); nombre de param inválido → 400.

## Sesión — 2026-12-15 · Agregado: motor de tareas genérico (pestaña «Tareas», `/api/tasks`)

La descarga de YouTube pasa a ser **uno de los kinds** de un motor de tareas
general: las tareas nuevas por consola se definirán como archivos `.py` que
devuelven **código de retorno + un mensaje corto de resultado** (contrato
acordado 2026-12-15).

### Agregado
- `src/tasks.rs` (nuevo): motor de tareas genérico.
  - Kinds: `youtube_subtitle`, `youtube_mp3` y `script` (tareas de consola:
    `python <script.py> [args]`, el script debe existir y terminar en `.py`).
  - Tres modos de planificación: `interval` (cada N minutos; presets UI
    1 h / 24 h / 168 h + personalizada), `timer` (una vez tras `delay_ms`,
    mín. 100 ms) y `datetime` (una vez a una fecha/hora futura, epoch-ms).
  - Contrato de las tareas script: `run_script()` captura exit code + stdout
    stderr y devuelve un mensaje corto (≤300 chars, primera línea); fallo →
    `"exit N: <detalle>"`.
  - One-shots (timer/datetime) se marcan `completed=true` ANTES de ejecutarse
    (crash-guard: nunca se re-disparan si el servidor cae a mitad).
  - `TaskStore` persiste cada tarea en `config/task_<id>.json` (escritura
    atómica). ID determinista FNV-1a del payload **incluyendo la
    planificación**: mismo payload+horario → actualización in-place; horarios
    distintos coexisten como tareas separadas (hallazgo del probe 2026-12-15).
- `src/main.rs`: `task_scheduler_loop` con precisión de milisegundos (despierta
  en el deadline exacto vía `Notify`, no polling de 5 s); 6 endpoints en
  `/api/tasks` (GET lista, POST crear, GET por id, PUT toggle, DELETE y
  POST `/<id>/run` ejecutar-ya) bajo `X-API-Token`; errores de validación
  estática responden **400**; cada ejecución queda en el action log
  (`task <id> (<kind>) scheduled run — executed: ok / failed: …`).
- `src/dashboard.html`: nueva pestaña **⏰ Tareas** — formulario con opciones
  dinámicas por kind (YouTube: URL/idioma/formato; script: ruta `.py` +
  argumentos), los 3 modos de planificación, y tabla con estado, última
  ejecución (exit code + mensaje) y acciones ▶ ejecutar-ya / ⏸ toggle / 🗑
  borrar.

### Verificado
- `cargo test` 33/33 en verde (4 lib + 26 bin, incluidas 9 nuevas unitarias
  del motor de tareas + 3 de integración); build release OK.
- Probe en vivo (`logs/probe_tasks.py`): **29/29 PASS** — 401 sin token;
  creación de tareas script (interval/timer/datetime) y youtube_subtitle;
  timer disparado solo en 3.0 s con `exit 0` + `probe-task-ok`; tarea
  fallida registrada como `exit 3: detail-boom`; datetime disparado; interval
  NO se ejecuta antes de su ciclo; validaciones 400 (script sin `.py`,
  delay < 100 ms, kind inválido); action log con las ejecuciones; run-now
  script y **descarga real de YouTube** (`subtitle ok: Rick Astley …`);
  toggle y limpieza final. El probe aplica backoff ante 429: el rate limiter
  (50 req/10 s, audit point 9) es una feature intencional y no se relaja.

## Sesión — 2026-12-15 · Restaurado: action log del heartbeat + `GET /api/heartbeat/log`

### Agregado
- `ActionLog` + `Heartbeat.action_log` (src/lib.rs): buffer de acciones acotado
  a 1000 entradas (`ACTION_LOG_CAP`), con timestamp UTC (`timestamp_from_epoch`,
  algoritmo civil sin dependencias externas), `record_action()` y
  `action_log_handle()` (`Arc<Mutex<..>>` para compartirlo entre el scheduler y
  la API). Convención del 2026-12-05, perdida en el refactor del 2026-12-14.
- El scheduler registra en el action log cada tarea programada ejecutada por el
  barrido periódico (subtítulos y MP3): `executed: ok`, `failed: <error>` o
  `execution error: <e>`. Se conserva la regla original: los ticks/barridos sin
  acciones no registran nada (el log no se llena de ruido).
- `GET /api/heartbeat/log` (requiere X-API-Token): devuelve
  `{success, count, cap, entries}` con el historial (máx. 1000, las más
  recientes al final). Registrada junto a `/api/heartbeat` y
  `/api/heartbeat/interval`.

### Verificado
- `cargo test` 24/24 en verde: 4 unitarias nuevas en src/lib.rs (ticks sin
  acciones no registran nada; `record_action` añade timestamp UTC; cap de 1000
  descarta las más antiguas; fechas conocidas del conversor de timestamps) +
  17 previas (smtp 15, pipeline 2) + 3 de integración.
- Probe en vivo (logs/probe_action_log.py): todo en PASS: endpoint 200 con {success,count,cap:1000,entries}; 401 sin token; log vacio mientras los cycles avanzan (regla "ticks sin acciones no registran nada" verificada en vivo); end-to-end OK: tarea programada ejecutada por el barrido y registrada como `2026-12-15T08:42:17Z scheduled subtitle task subtitle_dQw4w9WgXcQ executed: ok`; cleanup completado (schedule de prueba borrado, servidor detenido)

## Sesión — 2026-12-15 · Documentación: README.md actualizado + CHANGELOG completado (reconstrucción)

### Cambiado
- `README.md` (2026-12-15): actualizado para reflejar el estado actual —
  dashboard por pestañas (Terminal/Downloads/Email), búsqueda de YouTube,
  cookies.txt, auto-actualización de yt-dlp, secretos SMTP cifrados,
  funciones del .bashrc (init/open/stop-heartbeat), sección de variables de
  entorno reales (`HEARTBEAT_HOME`, `HEARTBEAT_PROJECT_ROOT`,
  `HEARTBEAT_PYTHON`, `HEARTBEAT_MP3_DOWNLOADS`, `HEARTBEAT_YTDLP_COOKIEFILE`,
  `HEARTBEAT_SMTP_KEY_FILE`…), referencia de API completada y sección
  «Estado actual del proyecto» (sección 7).
- `CHANGELOG.md`: se reconstruyeron desde el código (marcadas
  «reconstruido») las entradas que faltaban de la tarde/noche del
  2026-12-14: búsqueda de YouTube + cookies.txt + auto-update de yt-dlp,
  mudanza de `downloads/` y cifrado AES-256-GCM de los secretos SMTP.
  Las entradas antiguas que quedaron desfasadas llevan una nota.
- Runtime: eliminado `logs/heartbeat.pid` obsoleto (servidor parado,
  confirmado con pgrep). Los probes en vivo usaron su propio pid file y lo
  limpiaron al parar.

### Verificado
- `cargo test` 20/20 (17 unitarias: smtp 15 + pipeline 2; 3 de
  integración) — salida en `logs/cargo_test_final.log`.
- Probes en vivo 2026-12-15: `logs/probe_novedades.py` (status → 200,
  yt-dlp version → `2026.12.12`, cookies GET/POST-inválido/DELETE, search
  sin `q` → 400) y `logs/probe_search_fix.py` (search → 200, 15
  resultados).

## Sesión — 2026-12-15 · Corregido: `GET /api/youtube/search` devolvía 500 (`import os` faltante)

### Corregido
- `youtube_search()` en `src/pipeline.rs`: el script Python embebido leía
  `os.environ` (resolución del cookiefile) con solo `import sys, json` →
  `NameError: name 'os' is not defined`, el proceso Python salía con
  status 1 y el endpoint devolvía 500 en cada llamada. Arreglado:
  `import sys, json, os`. El bug se detectó al verificar en vivo el lote
  del 2026-12-14; el traceback fue visible gracias a que el stderr de
  Python se registra server-side (arreglo de la ronda 2).

### Verificado
- Tras `cargo build --release` (binario 2026-12-15 09:06) y re-probe:
  `search?q=rufus du sol` → 200 con 15 resultados (primero: «RÜFÜS DU SOL
  - Live from Joshua Tree»); `cargo test` 20/20. Probe:
  `logs/probe_search_fix.py`.

## Sesión — 2026-12-14 · YouTube: búsqueda en 2 pasos, cookies.txt y auto-actualización de yt-dlp (reconstruido el 2026-12-15)

### Añadido
- **Búsqueda de YouTube** `GET /api/youtube/search?q=` (query obligatoria,
  máx. 200 chars; 400 si falta o es demasiado larga): `youtube_search()`
  en `src/pipeline.rs` usa el extractor flat de yt-dlp (`ytsearch15:`,
  `extract_flat=in_playlist`, `skip_download`, quiet+noprogress — sin
  descargas) y devuelve hasta 15 resultados ligeros (video_id, title, url,
  duration, uploader, view_count). Corre en `spawn_blocking` para no
  bloquear los workers de tokio.
- **Dashboard, pestaña Downloads en 2 pasos**: «PASO 1 · Buscar (título,
  artista o URL)» (botón 🔍 o Enter) → lista de resultados → «PASO 2 ·
  Elige qué descargar» (audio/subtítulos, formato, calidad e idioma).
- **Gestión de cookies.txt** — `/api/youtube/cookies` GET/POST/DELETE
  (requiere token): subir/pegar un cookies.txt formato Netscape, validado
  antes de guardar (≥7 campos separados por tabulación por línea y al
  menos un dominio de YouTube; si no, 400 con instrucciones para exportar
  estando logueado — extensión «Get cookies.txt LOCALLY»). Se guarda en
  `config/cookies.txt` (0600). Todos los scripts yt-dlp del pipeline
  (list/download/búsqueda/MP3) pasan `cookiefile` cuando el fichero
  existe — mitigación de 429 y bot-checks. Overrides:
  `HEARTBEAT_YTDLP_COOKIEFILE` (ruta explícita) y `HEARTBEAT_PROJECT_ROOT`.
  `pipeline/youtube_subtitle_downloader.py` resuelve la ruta con
  `cookie_file()`. En el dashboard: estado «Cookies YouTube» + botones
  «🍪 Subir cookies.txt»/«✕ Quitar».
- **Versión y auto-actualización de yt-dlp** — `GET /api/youtube/ytdlp/version`
  (lee `yt_dlp.version.__version__` del venv del proyecto) y
  `POST /api/youtube/ytdlp/update` (`pip install --upgrade yt-dlp
  --disable-pip-version-check --retries 2 --timeout 60` dentro de `.venv`,
  sin sudo; responde old_version/new_version y conserva solo las últimas
  ~2000 chars del log de pip). En el dashboard: versión actual + botón
  «⟳ Actualizar» con confirmación.

### Verificado
- Probes en vivo 2026-12-15 (post-fix de `import os`): version → 200
  (`2026.12.12`); cookies GET → 200 `{"exists":false,…}`; cookies POST con
  dominio no-YouTube → 400 con mensaje accionable; cookies DELETE sin
  fichero → 200 «No había cookies que eliminar»; search sin `q` → 400;
  search válida → 200/15 resultados. (El endpoint de búsqueda se lanzó
  roto —NameError— y se corrigió el 2026-12-15; ver entrada superior.)
- `cargo test` 20/20.

## Sesión — 2026-12-14 · Descargas mudadas dentro del proyecto: `downloads/subtitles` y `downloads/mp3` (reconstruido el 2026-12-15)

### Cambiado
- Todas las descargas viven ahora dentro del árbol del proyecto:
  subtítulos en `<proyecto>/downloads/subtitles` y MP3 en
  `<proyecto>/downloads/mp3` (antes: rutas fijas, p. ej.
  `goose/youtube-mp3-downloader/downloads/` para MP3). Override para MP3:
  `HEARTBEAT_MP3_DOWNLOADS`; la raíz se resuelve con
  `HEARTBEAT_PROJECT_ROOT`/`project_root()`.
- `pipeline/youtube_subtitle_downloader.py`: `default_output_dir()`
  resuelve `<proyecto>/downloads/subtitles`; `src/pipeline.rs` pasa
  `output_dir` explícito en list/download/MP3 y los scripts embebidos
  usan el mismo criterio.

### Verificado
- Directorios creados el 2026-12-14 (14:43-15:29). Las entradas anteriores
  que citan MP3 en `goose/youtube-mp3-downloader/downloads/` se refieren a
  la ubicación antigua.

## Sesión — 2026-12-14 · SMTP: secretos cifrados en reposo (AES-256-GCM), sobreviven a reinicios (reconstruido el 2026-12-15)

### Añadido
- **Secretos cifrados en reposo**: master key de 32 bytes (getrandom) en
  `config/smtp_master.key` (0600; override `HEARTBEAT_SMTP_KEY_FILE`),
  generada en el primer uso y nunca sobrescrita (sobrescribirla haría
  indescifrables todos los secretos). Las contraseñas se cifran con
  AES-256-GCM en `config/smtp_secrets.enc` (0600, junto al config), con
  AAD que vincula cada secreto a su `config_id` (sealed box por secreto).
- **Las contraseñas sobreviven al reinicio** — queda superada la
  limitación «secretos en memoria» de la entrada «SMTP Mail» de más
  abajo: se descifran al cargar y se re-cifran en cada cambio (reescritura
  atómica del mapa completo). `GET /api/smtp/configs` sigue exponiendo
  solo metadatos (`has_password` ●/○).
- Resiliencia: fichero `.enc` ausente/corrupto → la config carga sin
  secretos (sin crash y sin perder el resto); blob manipulado → se descarta
  ese secreto y los demás descifran con normalidad.
- Nuevas dependencias en `Cargo.toml`: `aes-gcm = "0.11.1"`,
  `getrandom = "0.4.4"`.
- Tests unitarios de `src/smtp.rs` ampliados a 15 (roundtrip de
  persistencia con secretos cifrados en reposo, secreto ligado a su
  config_id vía AAD, y blob manipulado descartado sin perder los demás).

### Verificado
- `config/smtp_master.key` (0600) y `config/smtp_secrets.enc` (0600)
  presentes desde el 2026-12-14 13:48; `cargo test` 20/20 (2026-12-15).

## Sesión — 2026-12-14 · Pipeline YouTube/MP3: dependencias en `.venv` + parseo robusto

> *Nota (2026-12-15): las descargas se mudaron a `<proyecto>/downloads/` —
> ver la entrada «Descargas mudadas dentro del proyecto». El MP3 citado en
> Verificado estaba en la ubicación antigua (`goose/…/downloads/`).*

### Corregido
- **Descargas de MP3 fallaban con "Could not fetch video info"** aunque la
  URL fuera válida. Causas acumuladas, todas corregidas:
  1. `run_python_script` usaba el `python3` del PATH del servidor, que no
     tenía `yt_dlp`. Ahora resuelve el intérprete así: `$HEARTBEAT_PYTHON`
     → `.venv/bin/python3` del proyecto → `python3` del sistema. Se creó
     `heartbeat/.venv` con `yt-dlp`, `rich` y `click` (requirements de
     `goose/youtube-mp3-downloader`).
  2. `list_mp3_info` usaba `ydl.formats`, inexistente en yt-dlp moderno →
     `info.get('formats', [])`.
  3. El script de `download_mp3` usaba `pathlib.Path` antes de importarlo
     (`NameError`).
  4. yt-dlp imprimía progreso a stdout (separado por `\r`), contaminando la
     línea JSON final → `quiet`+`noprogress`, y el parseo ahora localiza el
     JSON buscando `{` desde el final de cada línea (`parse_pipeline_json`,
     aplicado a los 4 sitios que parsean stdout de scripts Python).
- **Los errores reales ahora llegan a la UI**: el handler de MP3 devolvía un
  mensaje genérico y ocultaba `info_result.error`; fallos como un 403 de
  YouTube (rate-limit) quedaban escondidos tras "Could not fetch video
  info". Además se loguea server-side el stdout cuando el parseo falla.

### Verificado
- API `/api/youtube/mp3/download` con URL real → `success: true` (MP3 de
  8.89 MB en `goose/youtube-mp3-downloader/downloads/`).
- `/api/youtube/list` (subtítulos) → `success: true`.
- `ffmpeg` en `/usr/bin/ffmpeg` (lo requiere `FFmpegExtractAudio`).

## Sesión — 2026-12-14 · Parada limpia del servidor (SIGTERM/SIGINT) + `stop-heartbeat`

### Corregido
- **El servidor no moría con señales**: un `kill`/`pkill` (SIGTERM) dejaba
  procesos huérfanos contando ciclos para siempre, y `Ctrl+C` nunca afectaba
  (el proceso corre despegado del terminal vía `nohup … &`, a propósito).
  Doble causa raíz:
  1. `main.rs` no tenía manejo de señales → se añade
     `HttpServer::shutdown_signal(...)` escuchando SIGINT *y* SIGTERM.
  2. El bucle del heartbeat vivía en `task::spawn_blocking(move || loop {…})`,
     una tarea bloqueada que nunca retorna: tras el graceful shutdown del
     HTTP, el drop del runtime esperaba en vano a esa tarea y el proceso
     quedaba vivo imprimiendo "Cycle N" (el puerto ya estaba liberado).
     Ahora el bucle vigila un `AtomicBool` (`hb_stop`) y sale en ≤50 ms;
     `main` lo activa justo después de `.run().await`.
- **Error de bind más claro**: si el puerto 9876 está ocupado, se imprime un
  diagnóstico explícito en vez del error genérico de io.

### Añadido
- **`stop-heartbeat`** en `~/.bashrc`: para el servidor con SIGTERM y escala
  a SIGKILL solo si hiciera falta; limpia el pid file y tiene fallback por
  `pgrep` si el pid file falta. La pista final de `init-heartbeat` ahora
  apunta a esta función.

### Verificado
- SIGTERM → proceso termina solo (exit 0), 0 líneas extra de log, puerto
  liberado; `stop-heartbeat` probado end-to-end contra la instancia real.

## Sesión — 2026-12-14 · UI por pestañas + refresh rate del heartbeat ajustable

### Añadido
- **Control del refresh rate del heartbeat**: la cabecera del dashboard
  muestra el intervalo actual (editable + botón ✓) y el contador de ciclos en
  vivo (poll cada 5 s). Nuevos endpoints protegidos por token:
  `GET /api/heartbeat` (estado + min/max) y `POST /api/heartbeat/interval`
  (body `{"interval_ms": n}`, rango 50..=60000 ms; 400 si se sale).
- **Persistencia del intervalo** en `config/heartbeat.json` (modo 0600,
  escritura atómica tmp+fsync+rename — mismo patrón que las configs SMTP),
  recargado al arrancar con fallback 600 ms ante archivo ausente/corrupto/
  fuera de rango. Verificado en vivo: 750 ms sobreviven a un reinicio.

### Corregido
- **El bucle del heartbeat ahora honra el intervalo configurado**: antes
  dormía 50 ms fijos por ciclo (~100 ms reales) e ignoraba el "600 ms" que
  se anunciaba al arrancar. El periodo real es ahora el intervalo pedido
  (a `tick()` se le restan sus 50 ms internos para no sumarlos).
- **Colisión de `app_data` en actix**: dos `web::Data<AtomicU64>`
  distintos colisionan porque actix indexa el app-data por TIPO (el segundo
  registro tapaba al primero y ambos extractores compartían el mismo
  contador — detectado en la verificación: `interval_ms` devolvía
  `cycle_number`). Solución: newtypes `HbInterval`/`HbCycle`.

### Cambiado
- **Dashboard en pestañas**: "⌨ Terminal" (shell + línea de comandos),
  "⬇ Downloads" (sección YouTube MP3) y "✉ Email" (sección SMTP), cada una
  con su propio scroll. El widget del heartbeat vive en la cabecera, visible
  desde cualquier pestaña. Tests: 17/17 en verde; build release sin warnings.

## Sesión — 2026-12-14 · Re-auditoría de seguridad del módulo SMTP (ronda 4)

### Corregido
- **F1 (HIGH) — Inyección de comandos SMTP / cabeceras vía `username`**:
  `validate_smtp_input` solo exigía username no vacío; con CRLFs en el
  username, `MAIL FROM:<username>` partía la conversación SMTP en comandos
  extraños (probe en vivo con servidor mock: se ejecutaron
  `RCPT TO:<attacker@evil.example>` y un `DATA` inyectado) y la cabecera
  `From:` del correo salía inyectable. Arreglo: validación rechaza
  espacios/caracteres de control y `< > " ' \ ; ,` en username (límites:
  label 100, username 254, password 512 chars) + saneado defensivo de
  CR/LF en `build_message` (config a mano no puede inyectar cabeceras).
- **F5 (LOW) — `server_greeting` se guardaba/devolvía crudo** desde el
  servidor remoto: ahora se sanea de caracteres de control y se limita a
  200 chars antes de persistir.

### Añadido
- **F2 (MEDIUM) — aviso de TLS sin cifrar**: con `tls:false`, AUTH LOGIN
  viaja en TCP a pelo (base64 no es cifrado). Las respuestas de
  add/set-password/send añaden un `WARNING: STARTTLS disabled…` y el
  checkbox del dashboard lleva tooltip recomendado-dejar-activado.
- 2 pruebas de regresión nuevas (username con inyección CRLF/ángulos
  rechazado; defensa de la cabecera `From`). Total: **14 unit + 3
  integración, 17/17 en verde**; build release sin warnings.

### Cambiado
- **F3 (LOW) — persistencia atómica de `config/smtp_configs.json`**:
  escritura a `*.json.tmp` (modo 0600 antes de renombrar) + `fsync` +
  `rename`, para que un corte a mitad de escritura no deje config
  truncada (antes `fs::write` directo sobre el fichero final).

### Documentado (riesgo aceptado)
- **F4 (INFO) — host:port arbitrario** en el alta de cuentas (tipo SSRF):
  cualquier destino es alcanzable, pero todas las rutas exigen token
  + validación de Host y el uso es local mono-usuario. Aceptado y
  anotado en `security_audit.md`.

## Sesión — 2026-12-14 · SMTP Mail (envío de correo con secretos en memoria)

> *Nota (2026-12-15): los secretos ya no viven solo en memoria — ver la
> entrada «SMTP: secretos cifrados en reposo (AES-256-GCM)». Las
> contraseñas sobreviven a reinicios.*

### Añadido
- Nuevo módulo `src/smtp.rs`: envío de correo vía **SMTP únicamente** (para
  notificaciones de salida no se necesita IMAP). Portado/adaptado del
  prototipo anterior (`/home/josedz/goose/heartbeat`), que guardaba
  credenciales IMAP+SMTP.
- Patrón de "secretos": la contraseña vive solo en un `HashMap` en memoria
  (`SmtpStore::secrets`); nunca se serializa, se loguea ni se devuelve por
  HTTP. `GET /api/smtp/configs` expone `has_password` en vez de la contraseña.
- Persistencia de la configuración (sin secretos) en
  `config/smtp_configs.json` con modo 0600. Tras reiniciar el servidor hay
  que reintroducir la contraseña (`POST /api/smtp/configs/<id>/password`);
  la UI lo indica con ● (secret presente) / ○ (sin secreto).
- Nuevos endpoints (todos bajo el middleware `ApiAuth`; el I/O de red corre
  en `spawn_blocking` según la convención del audit):
  - `GET /api/smtp/configs` — lista las cuentas guardadas.
  - `POST /api/smtp/configs` — verifica conexión (greeting, EHLO, STARTTLS,
    AUTH LOGIN) y guarda. Campos: `label`, `host`, `port`, `username`,
    `password`, `tls` (por defecto `true`).
  - `POST /api/smtp/configs/<id>/password` — (re)introduce el secreto con
    verificación previa contra el servidor.
  - `DELETE /api/smtp/configs/<id>` — borra configuración y secreto.
  - `POST /api/smtp/send` — envía un correo: `{config_id, to, subject, body}`.
- Validaciones de seguridad: `config_id` solo `smtp_` + dígitos; destinatario
  de una sola dirección (rechaza CR/LF, comas, espacios — inyección de
  cabeceras/listas); asunto saneado de caracteres de control; dot-stuffing
  RFC 5322 en el cuerpo; límite de 1 MB de body; timeouts de lectura/escritura
  TCP y de resolución DNS.
- Hook para notificaciones futuras: `smtp::send_smtp_email()` es el punto de
  entrada para enviar un correo al completarse una tarea programada (ver
  `execute_schedule` en `src/main.rs`).
- Dashboard (`/dashboard`): sección **SMTP Mail** — formulario de cuenta con
  verificación previa, lista de cuentas con botones Delete/Set password y
  formulario de correo de prueba.
- 9 pruebas unitarias en `src/smtp.rs` (vectores base64 RFC 4648, validaciones,
  dot-stuffing, fecha RFC 5322, roundtrip de persistencia). Las pruebas
  detectaron y corrigieron: día de la semana incorrecto en la cabecera `Date`
  (1970-01-01 fue jueves) y una constante errónea para el bisiesto 2024-02-29.

### Corregido
- **Respuestas SMTP multilínea** (`src/smtp.rs`): `smtp_expect_line` solo
  consumía la primera línea de la respuesta del servidor. Con servidores
  reales (Gmail/Outlook) que anuncian extensiones en varias líneas `250-`
  tras EHLO, la línea sobrante se leía como respuesta del comando
  siguiente y la verificación fallaba con
  `SMTP server replied unexpectedly to STARTTLS: 250-8BITMIME`. Ahora se
  aplica RFC 5321 §4.2/4.3: las líneas `<código>-` se consumen como
  continuación hasta la línea final (`<código><espacio>` o código a secas),
  con tope de 100 líneas. Nuevo helper `read_smtp_reply_line`; 3 pruebas de
  regresión (respuesta multilínea consumida por completo, código erróneo en
  continuación, código suelto `220`).

### Cambiado
- `Cargo.toml`: dependencia nueva `native-tls = "0.2"` (STARTTLS).
- `src/main.rs`: `mod smtp`, handlers y rutas `/api/smtp/*`, `app_data` con
  el `SmtpStore` cargado desde `config/smtp_configs.json`; documentación de
  la API en el banner de arranque.
- `README.md`: referencia de la API ampliada con `/api/smtp/*`.

## Sesión — 2026-12-14 · Endurecimiento de seguridad + documentación

### Añadido
- Middleware `ApiAuth` en `src/main.rs` que protege todas las rutas `/api/*`
  (puntos 1-2 del audit):
  - Token compartido en la cabecera `X-API-Token`. Se genera solo la primera
    vez (32 bytes aleatorios en hex), se persiste en `config/api_token`
    (modo 0600) y admite override con `HEARTBEAT_API_TOKEN`. Sin token → 401.
  - Validación del header `Host` (`127.0.0.1:9876` / `localhost:9876`):
    protección anti DNS-rebinding → 400.
- El dashboard (`/dashboard`) recibe el token inyectado servidor-side en el
  placeholder `__API_TOKEN__`: el uso en navegador no requiere configuración.
- `validate_task_id()`: acepta prefijo opcional (`subtitle_`/`mp3_`) seguido
  de exactamente 11 caracteres `[A-Za-z0-9_-]`; cualquier otro valor se
  rechaza con 400 antes de tocar el filesystem (cierra el path traversal,
  punto 3 del audit / HIGH).
- `README.md`: manual operativo — toolchain, compilación, arranque/parada
  manual y con las funciones de `.bashrc` (`init-heartbeat`, `open-heartbeat`),
  referencia de la API, gestión del token y estado del proyecto.
- Convención de runtime: log en `logs/heartbeat.log` y PID en
  `logs/heartbeat.pid` para la instancia en segundo plano.
- Este `CHANGELOG.md`.

### Cambiado
- `POST /api/youtube/execute/{task_id}` y `POST /api/youtube/mp3/execute/{task_id}`:
  antes eran GET y podían dispararse con un `<img>` desde cualquier web
  (punto 2 del audit / CRITICAL).
- Toggle de tareas programadas unificado a `PUT /api/youtube/schedule/{id}?enabled=`
  y `PUT /api/youtube/mp3/schedule/{id}?enabled=` (struct `EnabledQuery`;
  `web::Query<bool>` no deserializaba el parámetro).
- **Corrección 3 (punto 4 del audit / MEDIUM) — `spawn_blocking` en todo el
  servidor, completada y recompilada:**
  - Los 11 handlers de YouTube (6 de subtítulos + 5 de MP3) ejecutan la
    pipeline (subprocesses Python/yt-dlp) y las lecturas de config en hilos
    de bloqueo dedicados; los workers async de actix/tokio ya no se bloquean.
  - `schedule_scheduler_loop`: cada barrido de 5 min (list + execute de
    subtítulos y MP3) corre dentro de un `spawn_blocking`; el loop async solo
    hace el `sleep`.
  - El loop del heartbeat (`Heartbeat::tick()`, que duerme con
    `std::thread::sleep`) se ejecuta ahora en un hilo de bloqueo en lugar de
    dentro de un worker de tokio.
  - Nota técnica: los closures de `spawn_blocking` devuelven `SubtitleResult`
    (`Send`) y el `HttpResponse` se construye fuera del closure, porque el
    cuerpo por defecto de actix (`BoxBody`) contiene `dyn` y no es `Send`.
    Este bug impedía compilar la conversión parcial anterior (estaba aplicada
    en los 6 handlers de subtítulos pero nunca se había recompilado).

### Corregido
- Path traversal vía `task_id` en los endpoints execute/toggle de subtítulos
  y MP3 (punto 3 del audit / HIGH).
- Bloqueo de workers async por llamadas síncronas (yt-dlp, `Command::output`,
  sleep del heartbeat) — riesgo de DoS local (punto 4 del audit / MEDIUM).

### Verificación (2026-12-14)
- `cargo build` sin errores; `cargo test`: 3/3 (`tests/heartbeat_tests.rs`).
- Batería de humo 8/8: dashboard con token inyectado, 401 sin token, 400 con
  Host inválido, listas de schedules (subtítulos y MP3), task_id inválido →
  400, `POST /api/shell/execute` exit 0, URL inválida con error controlado.
- Toggle off/on real + `execute` POST sobre una tarea MP3 sintética
  (creada para la prueba y eliminada después de `config/`).
- Servidor relanzado con el binario nuevo: PID en `logs/heartbeat.pid`, log en
  `logs/heartbeat.log`; confirmado `Scheduler loop started` y `Cycle N`
  (heartbeat) tras el reinicio.

### Re-auditoría post-correcciones (2026-12-14)
- Revisión completa en frío (re-lectura de main.rs/pipeline.rs/lib.rs/
  dashboard.html + probes en vivo: `logs/reaudit_probe*.py`), registrada en
  la sección "RE-AUDIT" de `security_audit.md`.
- Resultado: puntos CRITICAL (1-2) y HIGH (3) **cerrados y verificados en
  vivo** (401/400/405/404 según probe; bind loopback-only confirmado con
  `ss`; doble validación de task_id en capa HTTP y pipeline).
- Matices nuevos documentados: el "panic" de `int(quality)` es un
  ValueError de Python contenido por `run_python_script` (sin panic Rust);
  hallazgos nuevos N1 (token completo en stdout → log, mode 600 como
  mitigación), N2 (comparación de token no constant-time, riesgo teórico)
  y N3 (stderr de Python ecoado al cliente, ligado al punto 7).

### Pendiente (del audit, no urgente)
- Punto 5 (MEDIUM): validar inputs de yt-dlp (`audio_format`, `quality` —
  `int(quality)` puede panear — y restringir URLs a youtube.com/youtu.be).
- Punto 6 (MEDIUM): el scheduler debe respetar `interval_minutes` (hoy
  ejecuta todas las tareas habilitadas cada 5 min, comportamiento demo).
- Puntos 7-11 (LOW): no eco de rutas internas/errores OS al cliente, log de
  auditoría de comandos shell, rate limiting, quitar paths hardcodeados,
  `cargo audit` periódico.

### Corregido — ronda 2 de auditoría (2026-12-14)

Puntos 5-11 del audit + hallazgos N1/N2, resueltos uno a uno y verificados
en vivo (probes en `logs/probe5.py` y siguientes):

- **Punto 5 (MEDIUM) — validación de inputs yt-dlp**: nuevas funciones
  `validate_youtube_url` / `validate_audio_format` / `validate_quality` en
  `src/main.rs` aplicadas a los 5 endpoints que aceptan URL/parámetros
  (`/api/youtube/download`, `/list`, `/schedule`, `/mp3/download`,
  `/mp3/schedule`): URLs restringidas a youtube.com/youtu.be (http/https) o
  id de 11 caracteres; `audio_format` con whitelist de 9 códecs; `quality`
  solo `best` o 1-4 dígitos. Devolución 400 con mensaje claro.
  Defense-in-depth: `valid_yt_inputs()` en `src/pipeline.rs` (capa pipeline)
  para que ningún valor inseguro alcance a los scripts Python embebidos.

- **Punto 6 (MEDIUM) — scheduler respeta `interval_minutes`**: ambos loops
  (subtítulos y MP3) comprueban ahora `pipeline::task_due(&task.next_run, …)`
  antes de ejecutar; tras correr una tarea se actualizan `last_run`/`next_run`
  en el config JSON. Con `interval_minutes > 0` la tarea solo corre cuando
  toca (antes: todas las habilitadas cada 5 min).
- **Punto 7 (LOW) — sin eco de rutas internas ni stderr crudo al cliente**:
  los errores pasan a mensajes genéricos (`"Task config not found"`,
  `"Internal task error"`); el stderr de Python/yt-dlp se registra
  server-side (`eprintln!` al log del servidor) y al cliente solo llega
  `Python process failed with status <code>` (cierra también N3).
- **Punto 8 (LOW) — auditoría de comandos shell**: cada llamada a
  `/api/shell/execute` se registra en `logs/shell_audit.log` (modo 0600,
  best-effort) con comando, exit code y timestamp.
- **Punto 9 (LOW) — rate limiting**: `RateLimiter` de ventana fija
  (50 peticiones / 10 s, `RATE_LIMIT_MAX_REQUESTS`/`RATE_LIMIT_WINDOW_SECS`)
  compartido por todos los workers vía `Arc`; se aplica en el middleware a
  toda ruta `/api/*` y devuelve 429 al exceder el límite.
- **Punto 10 (LOW) — paths hardcodeados parametrizados**: nueva
  `project_root()` (`HEARTBEAT_HOME` → ascenso desde el ejecutable buscando
  `Cargo.toml` → cwd). Overrides por env: `HEARTBEAT_API_TOKEN`,
  `HEARTBEAT_PROJECT_ROOT`, `HEARTBEAT_GOOSE_DIR`, `HEARTBEAT_MP3_DOWNLOADS`.
  Los valores previos quedan como fallbacks.
- **Punto 11 (LOW) — `cargo audit`**: sigue sin estar instalado en esta
  máquina; queda como paso manual periódico documentado.
- **N1 (LOW) — token fuera del log de arranque**: ya no se imprime el token
  completo; solo una fingerprint de 8 hex. El valor vive en
  `config/api_token` (0600). Override `HEARTBEAT_API_TOKEN` disponible.
- **N2 (LOW) — comparación de token en tiempo constante**: el middleware
  compara el token con una comparación constant-time (anti timing side-channel).

### Verificación final (2026-12-14, ronda 3)
- `cargo build --release` sin errores; `cargo test` 5/5.
- Auditoría en vivo sobre el binario release (probes `logs/aud3_probe.py` y
  `logs/aud3_probe2.py`): 401 sin token; 400 en URL `evil.com`,
  `audio_format` inválido y `quality` inválida; 404 genérico sin rutas
  internas en execute de tarea inexistente; rate limit con 429 en la
  petición 51 y recuperación tras la ventana; `shell_execute` OK y
  registrado en `shell_audit.log`; token completo ausente del log.
- Resultado global del audit: **puntos 1-10 y N1-N3 cerrados**; punto 11
  queda como mantenimiento manual. Detalle en la sección "FINAL AUDIT" de
  `security_audit.md`.

### Corregido — 404 en la raíz del sitio (2026-12-14)
- `src/main.rs`: añadidas las rutas `/` e `/index.html` sirviendo el mismo
  dashboard (con el token inyectado) que `/dashboard`. Síntoma: abrir
  `http://127.0.0.1:9876` en Firefox (o un bookmark antiguo a `/index.html`)
  devolvía 404 porque solo existían `/dashboard` y `/dashboard.html`.
  Verificado: las 4 rutas devuelven 200 con el dashboard (14196 bytes,
  token injectado). Servidor relanzado vía `init-heartbeat` (PID en
  logs/heartbeat.pid).

> Las secciones «Sesión» de arriba son el detalle del desarrollo diario;
> todo ese contenido quedó incluido en las releases v0.1.0 y v0.1.1.
> No hay nada sin publicar en este momento.

## [v0.1.1] — 2026-12-16
- Nuevo asset `heartbeat-linux-armv7` (ARMv7 32 bits, glibc >= 2.31): Raspberry Pi 2 con Pi OS 32-bit. Compilado via QEMU en contenedor arm32v7/ubuntu:20.04.


## [v0.1.0] — 2026-12-16
- CI de Release: binarios **solo Linux** — x86_64 y **ARM64 (Raspberry Pi 64 bits)** — compilados en contenedores ubuntu:22.04 (glibc >= 2.35: Ubuntu 22.04+, Debian 12, Pi OS Bookworm+). Fuera Windows/macOS.
- Dashboard HTML embebido en el binario (`include_str!`): en la otra máquina basta descargar el binario y ejecutarlo.
- Assets de la Release: `heartbeat-linux-x86_64`, `heartbeat-linux-arm64`, `heartbeatctl`.
