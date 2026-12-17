# Heartbeat — Servidor local (puerto 9876)

Dashboard web por pestanas (⌨ Terminal · ⬇ Downloads · ✉ Email · ⏰ Tareas · 📅 Calendario) + API local
para shell, busqueda y descarga de YouTube (subtitulos y MP3) y envio de
correo SMTP. Todas las rutas /api/* requieren el header X-API-Token (ver abajo).
Historial de cambios: [CHANGELOG.md](CHANGELOG.md) · Auditoría: [security_audit.md](security_audit.md).

## 0. Toolchain (esta maquina)

`cargo` no esta en el PATH por defecto. Antes de compilar:

    export PATH="$HOME/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin:$PATH"

El pipeline de YouTube (MP3/subtitulos) necesita `yt-dlp` y `ffmpeg`. Las
dependencias Python viven en `heartbeat/.venv` (con `yt-dlp`, `rich`,
`click`); el servidor las usa automaticamente con este orden de resolucion:
`$HEARTBEAT_PYTHON` -> `.venv/bin/python3` -> `python3` del PATH. yt-dlp vive
dentro de ese venv, por lo que el boton "Actualizar" del dashboard lo
actualiza con pip sin sudo (`POST /api/youtube/ytdlp/update`).

## 1. Compilar

    cd /home/josedz/heartbeat
    cargo build              # debug   -> target/debug/heartbeat
    cargo build --release    # release -> target/release/heartbeat
    cargo test               # pruebas unitarias

### Compilar en otra maquina (requisitos)

El repositorio no lleva artefactos de compilacion ni datos locales (`target/`,
`config/`, `logs/` y `downloads/` estan en `.gitignore`). Para compilar en
otro equipo solo necesitas:

1. **Rust estable** via [rustup](https://rustup.rs) (`curl --proto '=https'
   --tlsv1.2 -sSf https://sh.rustup.rs | sh`). Compilado y probado con
   rustc 1.100.x, edition 2021; `rust-toolchain.toml` fija el canal estable.
2. **Dependencias del sistema** (solo Linux, las pide `native-tls` ->
   OpenSSL del sistema):
   - Debian/Ubuntu: `sudo apt install build-essential pkg-config libssl-dev`
   - Fedora/RHEL: `sudo dnf install gcc pkg-config openssl-devel`
   - Windows y macOS no necesitan OpenSSL (native-tls usa Schannel /
     Security.framework del sistema).
3. **Red en el primer build** para descargar los crates (el `Cargo.lock`
   fija versiones exactas; despues de la primera vez funciona offline).
4. Opcional, solo para el pipeline de YouTube: `python3` con `yt-dlp` y
   `ffmpeg` (ver seccion 0).

Pasos:

    git clone https://github.com/jd-m0th/heartbeat.git
    cd heartbeat
    cargo build --release
    ./target/release/heartbeat

Al primer arranque se crean `config/` y el token de API (`config/api_token`,
32 bytes aleatorios, modo 0600) automaticamente; esos datos nunca se suben
al repositorio. El servidor escucha siempre en 127.0.0.1:9876.

### Binarios precompilados (GitHub Releases, sin compilar)

Cada tag `v*` dispara el workflow `.github/workflows/release.yml`, que
compila en GitHub (en contenedores con baseline de glibc viejo)
y adjunta a la Release:

- `heartbeat-linux-x86_64` — PC/servidor Linux 64 bits
- `heartbeat-linux-arm64` — **Raspberry Pi 3/4/5/Zero 2 W con sistema 64 bits**
  (glibc >= 2.35: Pi OS Bookworm+)
- `heartbeat-linux-armv7` — **ARMv7 32 bits**: Raspberry Pi 2, Pi 3 con Pi OS
  32 bits (glibc >= 2.31: Bullseye y Bookworm 32-bit)
- `heartbeatctl` — script de arranque/parado portable

Requisitos: glibc >= 2.35 en x86_64/arm64 (Ubuntu 22.04+, Debian 12, Fedora 36+,
Pi OS 64-bit); glibc >= 2.31 en armv7 (Pi OS 32-bit Bullseye/Bookworm). En la otra maquina solo hace falta descargar y ejecutar:

    # Linux x86_64
    curl -L -o heartbeat \
      https://github.com/jd-m0th/heartbeat/releases/latest/download/heartbeat-linux-x86_64
    chmod +x heartbeat && ./heartbeat

    # Raspberry Pi 64 bits
    curl -L -o heartbeat \
      https://github.com/jd-m0th/heartbeat/releases/latest/download/heartbeat-linux-arm64
    chmod +x heartbeat && ./heartbeat

    # Raspberry Pi 2 / Pi 3 con sistema 32 bits
    curl -L -o heartbeat \
      https://github.com/jd-m0th/heartbeat/releases/latest/download/heartbeat-linux-armv7
    chmod +x heartbeat && ./heartbeat

El binario lleva el dashboard HTML incrustado (no necesita `src/` a su
lado) y no depende de OpenSSL del sistema. El pipeline de YouTube sigue
necesitando `python3` + `yt-dlp` + `ffmpeg` en la maquina si se usa esa
pestana; el resto funciona standalone. Para otras plataformas (macOS,
Windows) o arquitecturas, compilar desde fuente (seccion 1).

## 2. Arrancar el servidor

### Metodo recomendado (cualquier maquina): `bin/heartbeatctl`

Script portable incluido en el repo; no depende de funciones del shell ni de
rutas fijas. Detecta el binario en este orden: `$HEARTBEAT_BIN` →
`target/release/heartbeat` → `target/debug/heartbeat` → `heartbeat` del PATH.

    bin/heartbeatctl start     # arranca en segundo plano (log + pid en logs/)
    bin/heartbeatctl status    # si esta corriendo y su PID
    bin/heartbeatctl logs      # tail -f del log
    bin/heartbeatctl open      # abre el dashboard en el navegador
    bin/heartbeatctl stop      # para el servidor (TERM y, tras 10s, KILL)
    bin/heartbeatctl restart   # stop + start
    bin/heartbeatctl build     # cargo build --release (solo si se compila)

Funciona igual con el binario descargado de Releases: copia el ejecutable a
la raiz del proyecto (o a cualquier sitio y usa `HEARTBEAT_BIN=/ruta/heartbeat`)
y lanza `bin/heartbeatctl start`.

### Instalar a PATH (opcional, maquinas sin compilacion)

Para poder ejecutar el servidor desde cualquier directorio sin ruta:

    install -Dm755 heartbeat ~/.local/bin/heartbeat        # el binario
    install -Dm755 heartbeatctl ~/.local/bin/heartbeatctl  # bin/heartbeatctl

(ya tienes `~/.local/bin` en el PATH en las distros modernas; si no, anade
`export PATH="$HOME/.local/bin:$PATH"` a tu `~/.bashrc`). Despues:

    heartbeatctl start    # gestiona log/pid como arriba
    heartbeat             # o en primer plano, Ctrl+C para parar

### Solo desarrollo local: funciones del .bashrc (esta maquina)

Estas funciones viven en el `~/.bashrc` de esta maquina; NO se distribuyen
(con ellas se sustituye `heartbeatctl build` + `start`). En `~/.bashrc` hay
dos funciones para esto (recargar con `source ~/.bashrc` tras editarlas):

- **`init-heartbeat`** — el metodo de arrastre completo:
  1. Exporta al PATH el toolchain estable de rustup (en esta maquina no
     hay toolchain por defecto configurado en rustup)
  2. `cargo build --release` (aborta si falla la compilacion)
  3. `pkill -f 'target/release/heartbeat'` para matar solo instancias
     anteriores del servidor (patron especifico, no cualquier proceso
     con "heartbeat" en el comando)
  4. Arranca `./target/release/heartbeat` con `nohup`, redirigiendo la
     salida a `logs/heartbeat.log` y guardando el PID en
     `logs/heartbeat.pid` (sobrevive al cerrar el terminal)
  5. Imprime el PID y el URL del dashboard (`http://127.0.0.1:9876/dashboard`)

- **`open-heartbeat`** — comprueba con `/api/heartbeat/status` que el
  servidor ya esta corriendo y abre el dashboard con `xdg-open` en
  `http://127.0.0.1:9876/dashboard`; si no, avisa de que hay que lanzar
  `init-heartbeat` antes. (La comprobacion no envia token, pero sirve
  igual: solo verifica que el servidor responde, y un 401 tambien cuenta
  como respuesta.)

Nota: ambas funciones fueron corregidas el 2026-12-14: antes abrían
`/index.html` (ruta inexistente → 404; el dashboard vive en `/dashboard`),
usan `pkill -f heartbeat` (demasiado ancho) y no guardaban .pid ni log.

### Manual

En primer plano (Ctrl+C para parar):

    ./target/debug/heartbeat

En segundo plano (recomendado, con log):

    nohup ./target/debug/heartbeat > logs/heartbeat.log 2>&1 &
    echo $! > logs/heartbeat.pid

Al arrancar imprime una fingerprint del token (8 hex; el valor completo no
se loguea) y crea config/api_token si no existe. El dashboard se sirve en
`/dashboard` y tambien en `/`, `/dashboard.html` e `/index.html` (las 4
rutas devuelven 200; antes la raiz daba 404).
(El binario de `init-heartbeat` es `target/release/heartbeat`; el de las
pruebas manuales suele ser el de `target/debug/`.)

## 3. Parar el servidor

    # Opcion preferida (cualquier maquina):
    bin/heartbeatctl stop
    # (SIGTERM graceful, escala a SIGKILL tras 10s; limpia logs/heartbeat.pid)

    # Solo en esta maquina: funcion stop-heartbeat del .bashrc
    stop-heartbeat

    # Opcion A: si guardaste el PID al arrancar
    kill $(cat logs/heartbeat.pid)

    # Opcion B: buscar el proceso por nombre
    pkill -f 'target/debug/heartbeat'

    # Opcion C: patron ancho (evitarlo; init-heartbeat ya usa el específico)
    pkill -f heartbeat
    #   Cuidado: casa cualquier proceso cuyo comando contenga "heartbeat"
    #   (editores, shells, grep...), no solo el servidor.
    #   El patron correcto para el servidor en release:
    #   pkill -f 'target/release/heartbeat'  (el que usa init-heartbeat)

    # Comprobar si sigue vivo:
    pgrep -af heartbeat

El servidor maneja SIGTERM/SIGINT (shutdown_signal + AtomicBool `hb_stop`):
muere limpio, suelta el puerto y el bucle del heartbeat sale en <=50 ms.

## 4. Token de API

- Se genera solo la primera vez y queda en config/api_token (permisos 600).
- Se puede fijar manualmente con la variable de entorno HEARTBEAT_API_TOKEN.
- En el log de arranque solo se muestra una fingerprint (primeros 8
  caracteres) y se compara en tiempo constante (anti timing side-channel).
- El dashboard (http://127.0.0.1:9876/dashboard) lo recibe inyectado en el HTML:
  en el navegador no hay que configurar nada.
- Las llamadas directas deben incluirlo como cabecera X-API-Token.

    TOKEN=$(cat config/api_token)
    curl -H "X-API-Token: $TOKEN" http://127.0.0.1:9876/api/youtube/schedules

Sin token -> 401. Con un Host que no sea 127.0.0.1:9876 o localhost:9876 -> 400
(proteccion anti DNS-rebinding). Mas de 50 peticiones /api/* en 10 s -> 429.

## 5. Variables de entorno opcionales

    HEARTBEAT_API_TOKEN         Fija el token de API (anula config/api_token)
    HEARTBEAT_HOME              Raiz del proyecto (si falta: ascenso desde el
                                ejecutable buscando Cargo.toml, luego cwd)
    HEARTBEAT_PROJECT_ROOT      Raiz que usan los scripts Python embebidos
    HEARTBEAT_PYTHON            Interprete del pipeline (si falta:
                                .venv/bin/python3 -> python3 del PATH)
    HEARTBEAT_MP3_DOWNLOADS     Salida de los MP3
                                (por defecto downloads/mp3 del proyecto)
    HEARTBEAT_YTDLP_COOKIEFILE  cookies.txt para yt-dlp
                                (por defecto config/cookies.txt)
    HEARTBEAT_SMTP_KEY_FILE     Master key de los secretos SMTP
                                (por defecto config/smtp_master.key)

## 6. Referencia rapida de la API

    POST /api/shell/execute                      Ejecuta un comando shell
                                                 (body JSON: {"command": "ls -la"};
                                                  cada llamada se registra en
                                                  logs/shell_audit.log)
    GET  /api/heartbeat                          Estado del heartbeat: interval_ms,
                                                 cycle_number, min/max y destino de
                                                 persistencia (config/heartbeat.json)
    POST /api/heartbeat/interval                 Cambia el refresh rate en caliente
                                                 (body: {"interval_ms": 600}, rango 50..60000;
                                                  se persiste en config/heartbeat.json)
    GET  /api/heartbeat/log                      Historial de acciones del heartbeat:
                                                 ejecuciones/fallos de tareas
                                                 programadas con timestamp UTC (max
                                                 1000 entradas; los ticks sin
                                                 acciones no registran nada)
    GET  /api/tasks                              Lista las tareas del motor generico
    POST /api/tasks                              Crea una tarea (ver contrato abajo)
    GET  /api/tasks/<task_id>                    Detalle de una tarea
    PUT  /api/tasks/<task_id>?enabled=...        Activa/desactiva una tarea
    DELETE /api/tasks/<task_id>                  Borra una tarea
    POST /api/tasks/<task_id>/run                Ejecuta YA una tarea (sync)
    GET  /api/tasks/scripts                      Scripts descubiertos en scripts/
                                                 + manifiestos (campos del formulario)
    GET  /api/events                             Lista recordatorios y cumples
    POST /api/events                             Crea un evento (recordatorio con
                                                 run_at_ms futuro, o cumpleanos con
                                                 month/day + time_hhmm opcional)
    DELETE /api/events/<event_id>                Borra un evento
    GET  /api/youtube/search?q=<consulta>        Busca en YouTube (hasta 15 resultados;
                                                 consulta max 200 caracteres)
    GET  /api/youtube/list?url=<url>             Lista subtitulos disponibles
    POST /api/youtube/download                   Descarga subtitulos
                                                 (body: {"url":..., "lang":"en", "format":"srt"})
    POST /api/youtube/schedule                   Programa descarga recurrente de subtitulos
                                                 (intervalo por defecto 60 min)
    GET  /api/youtube/schedules                  Lista tareas programadas
    PUT  /api/youtube/schedule/<task_id>?enabled=true|false
    POST /api/youtube/execute/<task_id>          Ejecuta YA una tarea (POST obligatorio)
    GET  /api/smtp/configs                        Lista cuentas SMTP guardadas
                                                 (expone has_password, nunca la contrasena)
    POST /api/smtp/configs                        Verifica (greeting/EHLO/STARTTLS/AUTH)
                                                 y guarda una cuenta SMTP
    POST /api/smtp/configs/<id>/password          (Re)introduce la contraseña
    DELETE /api/smtp/configs/<id>                 Borra una cuenta SMTP
    POST /api/smtp/send                           Envía correo {config_id, to, subject, body, html?}
                                                 (html opcional → multipart/alternative)
    GET  /api/youtube/cookies                    Estado de las cookies guardadas
    POST /api/youtube/cookies                    Sube cookies.txt (cuerpo = contenido en
                                                 formato Netscape; deben incluir cookies de
                                                 YouTube; se guarda 0600)
    DELETE /api/youtube/cookies                  Borra config/cookies.txt
    GET  /api/youtube/ytdlp/version              Version de yt-dlp instalada en el venv
    POST /api/youtube/ytdlp/update               Actualiza yt-dlp con pip dentro del venv
                                                 (sin sudo)
    (las rutas /api/youtube/mp3/... repiten el patron para MP3: download y
     schedule con body {"url":..., "audio_format":"mp3", "quality":"best"},
     schedules, schedule/<id>?enabled=... y execute/<id>)

Motor de tareas genericas (`/api/tasks`, pestana «Tareas» del dashboard):

- Kinds: `youtube_subtitle`, `youtube_mp3`, `script` (consola, desde
  scripts/) y `command` (comando de terminal via `sh -c`, <=500 chars).
- Planificacion: `{"mode":"interval","interval_minutes":60}` | `{"mode":"timer",
  "delay_ms":5000}` | `{"mode":"datetime","run_at_ms":<epoch-ms futuro>}`.
- Hora fija en cíclicas: `{"mode":"interval","interval_minutes":1440,
  "at":"06:00","first_due_ms":<epoch-ms del primer disparo deseado>}` (ambos
  campos juntos, solo en `interval`, `first_due_ms` futuro). El ancla se fija
  a `first_due − periodo`, así las ocurrencias caen **siempre a esa hora**;
  `at` además forma parte de la identidad de la tarea (distintas horas
  coexisten; la misma hora se actualiza in situ). La UI («a las HH:MM» en
  modo Cíclica) calcula `first_due_ms` en la tz del navegador; en semanales
  el día de la semana lo fija el primer disparo.
- Contrato de las tareas `script`/`command`: el cuerpo es
  `{"kind":"script","script":"scripts/x.py","params":[{"name":"url",
  "value":"https://…"}],"schedule":{…}}` o `{"kind":"command",
  "command":"df -h","schedule":{…}}`. El .py debe existir y devolver un
  **codigo de retorno** + un **mensaje corto de resultado** (primera linea de
  stdout, <=300 chars); los `params` se pasan al script como `--nombre valor`.
  Si falla, el motor registra `exit N: <detalle>` en last_result y en el log.
- Scripts descubiertos: todo `.py` en `scripts/` aparece en
  `GET /api/tasks/scripts`; un archivo hermano `<nombre>.manifest.json`
  (`{label, description, params:[{name,label,type,required,…}]}`) define los
  campos que el dashboard pinta dinamicamente. Primer script: 
  `scripts/check_website.py --url <url>` (estado de un sitio web). Un param
  con `"type":"select","options_from":"contacts"` se pinta como desplegable
  con la libreta de contactos (el valor enviado es el email). Los types
  `url`/`email`/`number`/`integer` se pintan como input nativo del navegador
  (validación automática). **El contrato completo para crear un script
  nuevo (5 pasos, esquema del manifiesto, CLI, exit-codes, correo, límite
  de 20 params y checklist) está en [`scripts/README.md`](scripts/README.md).**
- Notificacion por correo del resultado: `{"notify_config_id":"<id de una
  credencial SMTP YA guardada en /api/smtp/configs>","notify_to":"correo@…"}`.
  La credencial debe existir (si no, 400 al crear); el password se descifra al
  enviar y NUNCA se copia a la tarea. Best-effort: un fallo de envio no cambia
  el resultado de la tarea, solo se registra en el action log. `notify_to`
  admite VARIOS destinatarios separados por ',' (el dashboard los elige de la
  **libreta de contactos**: `GET/POST /api/contacts`, `DELETE
  /api/contacts/<email>`, gestionada en la pestana Email; el formulario de
  tareas es multiseleccion).
- Scripts .py que envian correo con credenciales guardadas: usa el helper
  `scripts/hb_mail.py` (biblioteca `send_mail(to, subject, body, html=None)`
  o CLI `--to/--subject/--body/--config/--html-file`). El script NO ve la
  password: hb_mail hace POST al API local `/api/smtp/send` con el id de la
  credencial y el servidor descifra el secreto desde `config/smtp_secrets.enc`.
  Si se pasa `html`, el correo sale como `multipart/alternative` (parte HTML
  + texto plano de respaldo, ambas en base64).
- Primer script "de producto": `scripts/daily_digest.py` — digest diario por
  correo: saludo con el nombre del contacto, agenda de hoy (recordatorios 🟠
  + cumpleaños 🎂 de `events.json` **más las tareas one-shot pendientes de
  ese día** leídas de `config/task_*.json`, con su hora), titulares de
  4 medios RSS (El País [ES], BBC Mundo [internacional] y los temáticos
  Ars Technica [tecnología] y Krebs on Security [ciberseguridad]; dedupe),
  precio BTC/ETH (CoinGecko) y clima (Open-Meteo, en tabla HTML titulada
  «Pronóstico — ciudad» con las próximas 5 franjas de 3 h —incluidas las
  de mañana— y prob. máx. de lluvia de las próximas 24 h). Params: `--to` (correo o nombre de la
  libreta), `--city` (admite «Ciudad, País», p. ej. «San Diego,
  Venezuela»), `--n` (titulares/medio, def. 5), `--config`; `--dry-run`
  imprime sin enviar. Solo
  biblioteca estándar y secciones tolerantes a fallos (con un reintento ante
  errores transitorios de red). Se envía en **HTML con titulares
  hipervinculados** a la noticia original (multipart/alternative; la versión
  texto plano queda de respaldo).
- Script `scripts/rss_watch.py` — vigilante RSS/Atom por correo: consulta
  las fuentes de `config/rss_watch.json` (RSS 2.0 **o** Atom, se detecta
  solo; se crea con ejemplos la primera vez) y envía un correo **sólo si
  hay entradas nuevas**. Estado en `config/rss_watch_state.json` (ids por
  guid/id/enlace, máx. 400 por fuente): la primera consulta de cada fuente
  la «siembra» sin avisar. `--dry-run` no consume el estado (se puede
  repetir). Gestión de fuentes: `--list`, `--add-feed URL [--name X]` (el
  nombre se deduce del feed), `--remove-feed URL`, `--init` (resembrar).
  Params para Tareas: `--to` (desplegable de la libreta de contactos;
  admite varios separados por ',' o ';'), `--feeds` (**campo «Añadir
  fuentes RSS/Atom» del formulario**: URLs separadas por ',' o ';' que se
  agregan a `config/rss_watch.json` antes de comprobar; las ya existentes
  se ignoran y las no legibles se añaden con aviso), `--n` (novedades
  máximas por fuente, def. 3), `--config` (credencial SMTP). HTML con titulares
  hipervinculados vía hb_mail (multipart/alternative). Solo biblioteca
  estándar; una fuente caída no impide revisar las demás (se avisa en el
  correo y en stdout; si TODAS fallan, exit 1).
- Script `scripts/changelog_summary.py` — resumen del CHANGELOG por correo
  **con IA local (Unsloth Studio)**: comprueba si `CHANGELOG.md` tiene
  entradas fechadas **hoy** (en los encabezados `##`); si no las hay,
  envía un correo corto «Sin cambios hoy» **sin llamar al modelo**. Si
  las hay, toma las N secciones más recientes (def. 5), las resume con
  el modelo cargado en Unsloth Studio (def. `Qwen4-35B-A3B-abliterated-Mix-31G`,
  base URL def. `http://127.0.0.1:8888/v1`; API compatible con OpenAI
  vía `/v1/models` + `/v1/chat/completions`, solo stdlib con urllib) y
  envía el resumen por hb_mail (HTML + texto plano). Params para Tareas:
  `--to` (desplegable de la libreta; admite nombre o correo, varios
  separados por ',' o ';'), `--model`, `--url`, `--entries` (1-20),
  `--config` (credencial SMTP). La API key se lee de `UNSLOTH_API_KEY`
  o del fichero `config/unsloth_api_key` (nunca se imprime). Comprueba
  que el modelo está disponible en `/v1/models` antes de generar (error
  claro con la lista si no; 401 indica key ausente/incorrecta). Si está
  descargado pero **no cargado**, lo carga él mismo vía `POST /v1/load`
  (con los ajustes guardados del modelo) y re-verifica antes de generar;
  ante 409 (generación en curso) reintenta hasta 30 veces cada 60 s.
  `--no-auto-load` (solo CLI) desactiva esto y falla con mensaje claro.
  `--dry-run` (solo CLI) imprime sin enviar. Requiere Unsloth Studio en
  marcha cuando hay novedades; si no responde, exit 1.
- Los one-shots (timer/datetime) se disparan una sola vez y quedan
  `completed:true`; la identidad de la tarea incluye la planificacion (mismo
  payload+horario actualiza in-place, horarios distintos coexisten).
- **Historial de ejecuciones** por tarea: cada ejecucion (programada o
  manual) se persiste en el JSON de la tarea (`history[]`, max. 50 entradas,
  mas reciente primero: fecha, exit code, mensaje y origen programada/manual).
  El desplegable «📋 Historial de ejecuciones» de la pestana Tareas lista cada
  ejecucion y muestra su detalle (salida verde exit 0 / rojo ≠0 + mensaje).
- Detener/reanudar tareas ciclicas: boton ⏸/↺ de la tabla (PUT
  /api/tasks/<id>?enabled=…); el scheduler ignora las tareas deshabilitadas.
  Los one-shots completados no se reactivan (se eliminan o se recrean).
- Fase anclada y politica de recuperacion (2026-12-15): las tareas ciclicas
  calculan su proximo disparo como `created_at_ms + n*periodo` — una ejecucion
  tardia (servidor detenido) o manual ya no desplaza el horario original.
  `schedule.catch_up` (opcional, default `true`): si un hueco vence hace mas
  de 5 min (`CATCH_UP_GRACE_MS`), con `true` se ejecuta una vez al reanudar;
  con `false` se consume el ciclo sin ejecutar (huella en el historial de la
  tarea + action log: «slot vencido sin catch-up, omitida»). Checkbox
  «⏭ Ejecutar pendientes al reanudar» en el formulario; los JSON antiguos
  cargan con default true.
- Pestana «📅 Calendario»: vista mensual de planificaciones (one-shots en su
  fecha; cíclicas reproducidas con la misma fase del motor; sub-diarias
  agrupadas como «🔁×N» por día; completadas/inactivas atenuadas) y detalle
  por día al hacer clic. Lee `/api/tasks`; sin cambios de backend.
- Recordatorios y cumpleaños en el calendario (`config/events.json`, API
  `GET/POST /api/events` + `DELETE /api/events/<id>`): el boton «➕
  recordatorio/cumple» crea un aviso puntual (🔔) o un cumple anual recursivo
  (🎂, hora local opcional; 29-feb solo en bisiestos). El scheduler avisa por
  correo los vencidos con credenciales guardadas (catch-up tras apagón incluido,
  un solo disparo por ocurrencia; sin correo solo se muestra en el calendario).
  El calendario sigue mostrando además las tareas pendientes.

Notas:
- Las contrasenas SMTP se guardan CIFRADAS en reposo (AES-256-GCM): blob en
  config/smtp_secrets.enc y master key en config/smtp_master.key (el id de
  la config actua como AAD). Sobreviven a reinicios: ya no hace falta
  reintroducirlas despues de un restart.
- El scheduler barre cada 5 min y solo ejecuta cada tarea cuando toca,
  segun su interval_minutes (last_run/next_run en el schedule_<id>.json).
- Las descargas caen dentro del proyecto: downloads/subtitles y
  downloads/mp3 (override: HEARTBEAT_MP3_DOWNLOADS).
- Action log del heartbeat restaurado (GET /api/heartbeat/log): el scheduler
  registra cada tarea programada ejecutada (ok/fallo/error) con timestamp UTC,
  buffer acotado a 1000 entradas; los ticks sin acciones no registran nada.
  Convencion del 2026-12-05 perdida en el refactor del 2026-12-14.

Ejemplos:

    TOKEN=$(cat config/api_token)
    H="X-API-Token: $TOKEN"

    # Shell
    curl -s -H "$H" -H 'Content-Type: application/json' \
         -d '{"command":"uptime"}' http://127.0.0.1:9876/api/shell/execute

    # Buscar en YouTube
    curl -s -H "$H" 'http://127.0.0.1:9876/api/youtube/search?q=rufus%20du%20sol'

    # Ejecutar una tarea programada (POST obligatorio)
    curl -s -X POST -H "$H" http://127.0.0.1:9876/api/youtube/execute/<task_id>

    # Activar/desactivar una tarea
    curl -s -X PUT -H "$H"          'http://127.0.0.1:9876/api/youtube/schedule/<task_id>?enabled=true'

Notas de seguridad vigentes (ver security_audit.md):
- Los task_id deben ser de 11 caracteres [A-Za-z0-9_-] (con prefijo opcional
  subtitle_/mp3_); cualquier otro valor se rechaza con 400.
- El servidor solo escucha en 127.0.0.1: no es accesible desde la red.

## 7. Estado actual del proyecto (2026-12-15)

Estructura del binario: `src/main.rs` (HTTP, middleware ApiAuth, rate limit,
scheduler de 5 min y scheduler de tareas con precision ms), `src/tasks.rs`
(motor de tareas generico: kinds youtube/script, planificacion interval/timer/
datetime), `src/pipeline.rs` (integracion con yt-dlp y los scripts Python
de `pipeline/`), `src/smtp.rs` (SMTP con secretos cifrados en reposo),
`src/lib.rs` (nucleo del heartbeat) y `src/dashboard.html` (UI por pestanas:
Terminal / Downloads / Email / Tareas).

Seguridad (rondas 1-4; detalle en security_audit.md y CHANGELOG.md):
- Rondas 1-3 (2026-12-14): token de API + validacion de header Host,
  endpoints execute en POST + task_id validado, spawn_blocking en los 11
  handlers de YouTube + scheduler + heartbeat, validacion de inputs yt-dlp
  (audio_format/quality), errores genericos sin rutas internas, audit log
  de shell en logs/shell_audit.log, rate limiting 50 req/10 s con 429,
  paths parametrizables, token solo como fingerprint en el log y
  comparacion constant-time. Puntos 1-10 y N1-N3 cerrados; unico pendiente
  manual: `cargo audit` periodico (no instalado en esta maquina).
- Ronda 4 (modulo SMTP, 2026-12-14): corregida la inyeccion de comandos/
  cabeceras via username (F1, HIGH), aviso de AUTH sin cifrado cuando
  tls:false (F2), persistencia atomica de smtp_configs.json (F3) y
  saneado de server_greeting (F5). F4 (host:port arbitrario, tipo SSRF)
  aceptado como riesgo documentado (uso local con token + Host).

Hitos funcionales (2026-12-14, ver CHANGELOG.md):
- Modulo SMTP completo (envio de correo; cuentas con verificacion previa).
- UI por pestanas + control del refresh rate del heartbeat en la cabecera
  (persistido en config/heartbeat.json con escritura atomica).
- Parada limpia con SIGTERM/SIGINT + funcion `stop-heartbeat` en el .bashrc.
- Pipeline reparado: dependencias en `.venv`, parseo robusto del JSON de
  yt-dlp (quiet+noprogress) y errores reales visibles en la UI.
- Corregido el 404 en la raiz: /, /dashboard, /dashboard.html e /index.html
  sirven todas el dashboard.

Novedades posteriores a las rondas de auditoria (2026-12-14 tarde/noche;
registradas en CHANGELOG.md el 2026-12-15):
- Busqueda de YouTube (GET /api/youtube/search?q=) integrada en el
  dashboard: PASO 1 buscar -> PASO 2 elegir audio/subtitulos, formato,
  calidad e idioma. (Corregido el 2026-12-15 un `import os` faltante que
  la hacia fallar con 500; ver CHANGELOG.)
- Gestion de cookies.txt (/api/youtube/cookies GET/POST/DELETE) para
  mitigar 429 y bot-checks; se guardan en config/cookies.txt (0600) y
  yt-dlp las usa automaticamente (override: HEARTBEAT_YTDLP_COOKIEFILE).
- Version y auto-actualizacion de yt-dlp (/api/youtube/ytdlp/version y
  /update, pip dentro del venv, sin sudo) con boton en el dashboard.
- Secretos SMTP cifrados en reposo (AES-256-GCM, master key en
  config/smtp_master.key): las contrasenas ya NO se pierden al reiniciar.
- Descargas dentro del proyecto: downloads/subtitles y downloads/mp3
  (override: HEARTBEAT_MP3_DOWNLOADS).

Runtime:
- El servidor NO esta en marcha (comprobado con pgrep el 2026-12-15 tras
  los probes en vivo; el PID obsoleto anterior fue eliminado). Comprobar
  con `pgrep -af 'target/(release|debug)/heartbeat'` y arrancar con
  `init-heartbeat` (seccion 2). Log: logs/heartbeat.log.
- config/ contiene: api_token (0600), heartbeat.json (interval_ms),
  smtp_configs.json, smtp_master.key, smtp_secrets.enc y un
  schedule_<task_id>.json por tarea programada (actualmente hay una tarea
  de subtitulos activa, cada 60 min). El scheduler barre cada 5 min.

Si el puerto esta ocupado ("Address already in use"):

    pgrep -af heartbeat          # ver quien ocupa el 9876
    kill <pid>                   # y relanzar

Pruebas (verificadas el 2026-12-15):

    cargo test                   # 32/32 en verde (unitarias de smtp, pipeline,
                                 # action-log, tareas y catch-up/fase anclada)
                                 # + integracion; probe en vivo: logs/probe_catch_up.py
| `log_backup_mail.py` | Envía los logs de `logs/` como adjuntos (.gz) y los vacía/borra localmente si el envío sale bien; no detiene el heartbeat | `scripts/log_backup_mail.py --to <email>` |
