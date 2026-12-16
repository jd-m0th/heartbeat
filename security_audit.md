# Heartbeat Project — Security Audit (2026-12-14)

Scope: src/main.rs, src/pipeline.rs, src/lib.rs, src/dashboard.html, Cargo.toml, pipeline/youtube_subtitle_downloader.py

## CRITICAL
1. Unauthenticated shell execution: POST /api/shell/execute runs `sh -c <command>` (main.rs ~line 57) with no auth, allowlist, or audit log. Any local process — and any webpage via DNS rebinding — gets a shell.
2. No Host/Origin validation + state-changing GET endpoints:
   - Server never checks Host header → DNS-rebinding attacks defeat the 127.0.0.1 binding.
   - GET /api/youtube/execute/{task_id} and /api/youtube/mp3/execute/{task_id} trigger downloads via GET (fireable by <img> from any site).
   Fix: shared-secret token on all /api/* routes; validate Host in {127.0.0.1:9876, localhost:9876}; make execute endpoints POST.

## HIGH
3. Path traversal via task_id: format!(".../config/schedule_{}.json", task_id.replace("subtitle_","")) in execute_schedule, execute_mp3_schedule, toggle_task, execute_task. No validation; `..` sequences escape config/ (toggle writes files).
   Fix: validate ^[a-zA-Z0-9_-]{11}$ or canonicalize and verify prefix.

## MEDIUM
4. Blocking calls on async workers: synchronous Command::output() inside async handlers (list_subtitles, download_mp3, etc.) and inside schedule_scheduler_loop; Heartbeat::tick() sleeps on a tokio worker. DoS risk.
   Fix: spawn_blocking for pipeline calls; scheduler via blocking task or channel.
5. Unvalidated yt-dlp inputs: audio_format/quality unvalidated (int(quality) panics on garbage); arbitrary URLs reach yt-dlp's broad extractor set.
   Fix: whitelist formats, quality = best|\d{1,4}, restrict URLs to youtube.com/youtu.be.
6. Scheduler ignores interval_minutes: every enabled task runs every 5 minutes ("demo" comment); last_run/next_run never updated. Throttle/ban + reliability risk.

## LOW
7. Info disclosure: internal absolute paths and raw OS errors echoed to clients (dashboard(), execute handlers).
8. No audit log of shell commands (action-logging convention from the Python-era design not implemented).
9. No rate limiting.
10. Hardcoded /home/josedz/... paths in Rust and embedded Python (sys.path); couples to /home/josedz/goose/youtube-mp3-downloader.
11. Supply chain: deps lean (actix-web 4, tokio 1, serde, regex), Cargo.lock committed. Run `cargo audit` periodically (not installed in this environment).

## GOOD (already in place)
- Bound to 127.0.0.1 only.
- Python invoked via argv, no shell interpolation → no injection.
- Dashboard uses textContent → no DOM XSS.
- No hardcoded secrets found.
- spawn_blocking used for shell handler.

## Priority
1+2 (auth token, Host check, POST execute) → 3 (task_id validation) → 4 (spawn_blocking) → 5/6.


---

## RE-AUDIT (2026-12-14, post-fixes)

Re-check after fixes 1-3 (token+Host auth, POST execute + task_id validation,
spawn_blocking everywhere). Method: full re-read of src/main.rs, src/pipeline.rs,
src/lib.rs, src/dashboard.html + live probes against the running server
(logs/reaudit_probe.py, logs/reaudit_probe2.py).

### Verified fixed (live-probed)
- [x] Item 1 (CRITICAL): 401 without token on any /api/*; token auto-generated,
      persisted config/api_token mode 600, HEARTBEAT_API_TOKEN override works.
- [x] Item 2 (CRITICAL): Host validation returns 400 for evil hosts — on /api/*
      AND on /dashboard (check runs before the /api branch); "localhost:9876"
      accepted. GET execute / GET mp3 execute / GET toggle now return 405.
- [x] Item 3 (HIGH): task_id validated at BOTH layers (HTTP validate_task_id +
      pipeline valid_video_id — defense in depth). Traversal probes
      (..%2F..%2Fetc%2Fpasswd, embedded /, '!' chars, PUT toggle) -> 400/404.
- [x] Item 4 (MEDIUM): spawn_blocking on all 11 YouTube handlers, the scheduler
      sweep and the heartbeat loop. Technical note: actix HttpResponse is not
      Send (BoxBody contains dyn), so blocking closures return SubtitleResult
      and the response is built in the async handler.
- Previous GOOD items re-confirmed: loopback-only bind (ss: 127.0.0.1:9876),
      no innerHTML/eval in dashboard (textContent only, token via header,
      nothing in localStorage), Python invoked via argv (no shell), panics
      inside blocking tasks surface as JoinError -> 500 JSON (no server crash).

### Still open (unchanged by this round)
- Item 5 (MEDIUM): audio_format/quality still unvalidated. Severity nuance:
      the "panic" is a Python ValueError, contained by run_python_script
      (non-zero exit -> Err with stderr); no Rust panic. Residual risk =
      unvalidated yt-dlp options + arbitrary URLs reaching the broad
      extractor set.
- Item 6 (MEDIUM): scheduler still ignores interval_minutes (demo behavior:
      every enabled task runs every 5 min); last_run/next_run never updated.
- Item 7 (LOW): confirmed live — error bodies echo internal absolute paths
      ("Task config not found at /home/josedz/heartbeat/config/...") and raw
      Python/yt-dlp stderr is returned to the client.
- Item 8 (LOW): no audit log of shell commands executed via /api/shell/execute.
- Item 9 (LOW): no rate limiting; spawn_blocking pool caps concurrency but
      unbounded yt-dlp process spawning remains possible.
- Item 10 (LOW): hardcoded paths (config dir, /home/josedz/goose/youtube-
      mp3-downloader/downloads output dir).
- Item 11 (LOW): cargo audit still not run (not installed in this environment).

### New findings (this re-audit)
- N1 (LOW): the full API token is printed to stdout at startup and therefore
      persisted in logs/heartbeat.log. Mitigated: log file is mode 600, but
      the token survives in log copies/backups. Suggestion: print only a
      fingerprint (e.g. first 8 hex chars) or skip printing.
- N2 (LOW/INFO): token comparison uses == (not constant-time). With a
      256-bit random token on a loopback-only socket, timing attacks are
      impractical; fix opportunistically if the middleware is touched anyway.
- N3 (INFO): run_python_script returns the subprocess' full stderr to the
      client (feeds item 7); consider a sanitized error message.

### Verdict
CRITICAL and HIGH items are closed and verified. Remaining: MEDIUM 5-6 and
LOW 7-11 plus N1-N3 — none blocking for local single-user use; item 6 is the
most user-visible (scheduler runs tasks far more often than configured).


---

## FINAL AUDIT (2026-12-14, ronda 3 — cierre del hardening)

Verificación en frío + probes en vivo sobre el binario release recompilado
(`cargo build --release` OK, `cargo test` 5/5). Probes:
`logs/aud3_probe.py` y `logs/aud3_probe2.py`.

### Estado por punto

| Punto | Nivel | Estado | Evidencia |
|-------|-------|--------|-----------|
| 1 shell sin auth | CRITICAL | CERRADO | 401 sin token; token 0600 en config/api_token |
| 2 Host/GET state-changing | CRITICAL | CERRADO | 400 Host inválido; execute es POST; task_id validado |
| 3 path traversal task_id | HIGH | CERRADO | validate_task_id (11 chars [A-Za-z0-9_-]); 400 en `..`/inválidos |
| 4 workers async bloqueados | MEDIUM | CERRADO | spawn_blocking en 11 handlers + scheduler + heartbeat |
| 5 inputs yt-dlp | MEDIUM | CERRADO | validate_youtube_url/audio_format/quality + valid_yt_inputs en pipeline; probes: 400 en evil.com, format/quality inválidos |
| 6 interval_minutes ignorado | MEDIUM | CERRADO | task_due(&task.next_run) en ambos loops; last_run/next_run actualizados tras ejecutar |
| 7 eco de rutas/stderr internos | LOW | CERRADO | mensajes genéricos ("Task config not found" sin /home/); stderr → solo log server-side (probe: body sin rutas internas) |
| 8 sin audit log de shell | LOW | CERRADO | logs/shell_audit.log (0600) con cmd/exit/ts; probe: comando registrado |
| 9 sin rate limiting | LOW | CERRADO | RateLimiter 50 req/10 s compartido (Arc) en middleware /api/*; probe: 429 en petición 51, OK tras ventana |
| 10 paths hardcodeados | LOW | CERRADO | project_root() + HEARTBEAT_HOME/PROJECT_ROOT/GOOSE_DIR/MP3_DOWNLOADS/API_TOKEN (fallbacks conservados) |
| 11 cargo audit | LOW | ABIERTO (manual) | cargo-audit no instalado en la máquina; mantener como paso periódico manual |
| N1 token en log | LOW | CERRADO | arranque imprime solo fingerprint 8 hex; probe: token completo ausente del log |
| N2 comparación ==| INFO | CERRADO | comparación constant-time en ApiAuth |
| N3 stderr Python al cliente | INFO | CERRADO | run_python_script sanitiza (status code genérico); stderr va a eprintln |

### Matices observados (no bloqueantes)
- `execute` sobre tarea inexistente devuelve HTTP 200 con
  `{"success":false,"message":"Task config not found"}` en vez de 404;
  el mensaje es genérico (sin fuga de rutas), solo es una-choice de estilo
  frente al 404 de otros handlers.
- Los fallbacks hardcodeados de HEARTBEAT_GOOSE_DIR/HEARTBEAT_MP3_DOWNLOADS
  persisten en el código como defaults si faltan las env vars.
- Rate limiter por proceso y ventana fija; suficiente para uso local
  mono-usuario (evita rajadas, no es un limiter distribuido).

### Veredicto
Hardening completo: 13/14 ítems cerrados y verificados (en vivo o en código);
el único pendiente es el mantenimiento manual `cargo audit` cuando haya
red/disponibilidad. El servidor queda apto para uso local en 127.0.0.1.

## RE-AUDITORÍA SMTP (2026-12-14, ronda 4 — módulo nuevo post-auditoría)

Ámbito: `src/smtp.rs` + endpoints `/api/smtp/*` + sección SMTP del
dashboard (añadidos después de la ronda 3) y barrido de regresión de las
correcciones anteriores.

Método: revisión de código + servidor SMTP mock en 127.0.0.1:8025
(EHLO multilínea, sin STARTTLS) + probes en vivo contra el servidor real.

### F1 (HIGH) — Inyección de comandos SMTP / cabeceras vía `username` — CORREGIDO
- Síntoma: `validate_smtp_input` solo exigía username no vacío. El
  username llega al cable como `MAIL FROM:<username>` y como cabecera
  `From:` cruda. Probe en vivo: username con CRLFs → el mock registró
  comandos inyectados ejecutándose (`RCPT TO:<attacker@evil.example>`,
  un `DATA` completo). AUTH LOGIN era seguro (base64), el resto no.
- Arreglo: validación rechaza espacios, caracteres de control y
  `< > " ' \ ; ,` en username; límites label≤100, username≤254,
  password≤512. Defensa en profundidad: `build_message` filtra CR/LF del
  valor `From` (config editada a mano tampoco inyecta). 2 tests nuevos.
- Verificación en vivo tras el arreglo: username CRLF → 400; alta+envío
  legítimos → 200.

### F2 (MEDIUM) — AUTH LOGIN en texto plano con `tls:false` — CORREGIDO (aviso)
- base64 no es cifrado: sin STARTTLS la contraseña viaja en claro por TCP.
- Arreglo: las respuestas de add/set-password/send incluyen
  `WARNING: STARTTLS disabled…` cuando tls=false; tooltip en el checkbox
  del dashboard. Riesgo residual documentado (uso local/LAN de confianza).

### F3 (LOW) — Persistencia no atómica de `config/smtp_configs.json` — CORREGIDO
- `fs::write` directo podía dejar config truncada si el proceso caía a
  mitad de escritura. Ahora: tmp (0600 antes de renombrar) + fsync +
  `rename` atómico.

### F4 (INFO) — host:port arbitrario al alta de cuentas (tipo SSRF) — ACEPTADO
- El token + validación de Host ya protegen las rutas; uso local
  mono-usuario. Documentado, sin cambio.

### F5 (LOW) — `server_greeting` remoto se guardaba/devolvía crudo — CORREGIDO
- Se sanea de caracteres de control y se limita a 200 chars al guardar.

### Regresiones verificadas (rondas 1-3 siguen en pie)
- ApiAuth: sin token → 401 (en vivo). Host header inválido → 400 (en vivo).
- `validate_task_id` intacto; traversal en id SMTP → 400/404 sin tocar FS.
- Límites subject/body → 400 (en vivo). Dashboard: `esc()` en innerHTML.
- Fix multilínea SMTP (250-8BITMIME) verificado E2E contra servidor real
  multilínea: alta de cuenta → 200; envío capturado con dot-stuffing ok.

### Estado final
14 pruebas unitarias + 3 de integración en verde; build release sin
warnings; servidor reiniciado con el binario corregido (PID en
`logs/heartbeat.pid`); configs de prueba borradas vía API (0 restantes).

### Veredicto
Módulo SMTP apto para uso local. Pendiente futuro (no bloqueante):
`cargo audit` con red, y CONNECT/STARTTLS estricto si se expusiera a
otros hosts.

## AUDITORÍA COMPLETA (2026-12-15, ronda 5 — cierre cybersec)

Ámbito: TODO el proyecto (revisión de robustez + cybersec), sobre el
estado posterior a las rondas 1-4 y a la auditoría de robustez del
2026-12-15. Método: revisión de código línea a línea + `cargo audit` +
probes en vivo contra el servidor real (`logs/aud5_probe.py`, 13 checks).

### S1 (MEDIUM) — `/dashboard` servía el token API en claro — CORREGIDO
- Síntoma: el HTML del dashboard incrustaba `API_TOKEN = "<token
  completo>"` sin autenticación previa: cualquier petición local (u otra
  página vía `<script src>`) podía leerlo y con él obtener control total
  de la API, incluido `/api/shell/execute` (`sh -c`).
- Arreglo: el token solo se inyecta en el HTML si la petición ya trae un
  `X-API-Token` válido; en cargas anónimas la página pide el token una
  vez por sesión (`prompt` + `sessionStorage`) y lo descarta si el
  servidor responde 401 (token obsoleto).
- Verificación en vivo: dashboard anónimo → 200 sin token en el HTML;
  con token → 200 con token embebido. Probe checks 1-2.

### S2 (LOW) — Tareas `command` sin registro de auditoría — CORREGIDO
- Síntoma: solo `/api/shell/execute` escribía en `logs/shell_audit.log`;
  las tareas de tipo comando ejecutaban `sh -c` sin trazas.
- Arreglo: `audit_shell` ahora acepta un parámetro `source`; las tareas
  registran `"src": "task:<id>"` (la API sigue usando `"src": "api"`).
- Verificación en vivo: alta de tarea command + run manual → línea
  `{"src": "task:cmd_…", "cmd": "echo aud5_probe_ok", "exit": 0}` en el
  audit log. Probe check 6.

### S3 (LOW) — Sin cabeceras de seguridad HTTP — CORREGIDO
- Toda respuesta lleva ahora `X-Content-Type-Options: nosniff`,
  `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer` y una CSP
  ceñida (página autocontenida: solo `self` + inline scripts/styles).
- Verificación en vivo: presentes en 200 y en 401. Probe checks 1/4.

### D1 (dependencias) — `cargo audit` — PARCIAL (2 avisos aceptados)
- Encontrados 5 advisories; `cargo update` subió `serde_json`
  1.0.154 → 1.0.157, resolviendo 3 (stack overflow al parsear,
  `RawValue`, bool en claves).
- Restantes SIN fix upstream, clavados por actix-web 4.23.1 (última 4.x):
  - `cookie` RUSTSEC-2026-0594: inaccesible — el servidor nunca hace
    fork ni usa cookies.
  - `h2` RUSTSEC-2026-0258: inaccesible — el bind es HTTP/1.1 puro
    (`127.0.0.1:9876`, sin TLS/ALPN h2), h2 nunca se ejercita.
- Pasada limpia: `cargo audit --ignore RUSTSEC-2026-0594
  --ignore RUSTSEC-2026-0258`.

### P1 (permisos) — `config/contacts.json` y `events.json` a 0644 — CORREGIDO
- `save_contacts`/`save_events` fijan 0600 en el tmp antes del rename
  (mismo patrón que el resto de la escritura atómica). El directorio
  `config/` ya era 0700. Archivos existentes corregidos a 0600.

### Verificado sin cambios (regresiones en pie)
- Escapado HTML completo del digest (`_esc`; enlaces solo `http`; la
  ciudad no entra en fragmentos HTML). Host-check en TODAS las rutas
  (Host malicioso → 400, probe check 3). 401 sin token en `/api/*` con
  comparación en tiempo constante; rate limiter en `/api/*` (checks 4/7).
- Validación de ids de tarea: traversal `..%2F..%2Fetc` rechazado
  (405 — GET no está ruteado, el handler nunca corre; check 5).
- Logs 0600, token 0600, `config/` 0700.

### Estado final
52 pruebas (unitarias + integración) en verde; `cargo clippy
--all-targets` en 0 avisos; build release limpio; servidor reiniciado
con el binario corregido (PID en `logs/heartbeat.pid`); probe en vivo
`logs/aud5_probe.py`: 13/13 PASS.

### Veredicto
Cierre de la ronda cybersec: sin hallazgos abiertos. Riesgos
residuales aceptados y documentados: F2 (AUTH LOGIN sin STARTTLS en
LAN de confianza) y D1 (2 advisories de actix-web inaccesibles).
