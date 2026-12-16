//! Generic pipeline task engine (refactor 2026-12-15).
//!
//! A `PipelineTask` couples WHAT to run (a `kind` + payload) with WHEN to
//! run it (a schedule). Three kinds ship today:
//!
//!   * `youtube_subtitle` — download subtitles via the yt-dlp pipeline
//!   * `youtube_mp3`      — download audio via the yt-dlp pipeline
//!   * `script`           — run a console `.py` script from the project.
//!     Contract for future task types: exit code 0 = success; the first
//!     non-empty stdout line (or stderr on failure) becomes the short
//!     result message (max 300 chars). New task types plug in here
//!     without touching the scheduler or the dashboard form.
//!
//! Three scheduling modes:
//!
//!   * `interval` — every `interval_minutes` (UI presets: cada hora /
//!     diaria / semanal / personalizada). First run happens one full
//!     interval after creation (no immediate fire).
//!   * `timer`    — one-shot, `run_at_ms = creation + delay_ms`
//!     (100 ms .. 10 years).
//!   * `datetime` — one-shot at an absolute epoch-millisecond instant
//!     (the dashboard computes it from a datetime-local input, so the
//!     user's local timezone is honoured client-side).
//!
//! One-shot tasks (timer/datetime) fire exactly once: the scheduler marks
//! them `completed` BEFORE running (crash-safe against re-fire). The
//! generic scheduler loop is deadline-driven with millisecond precision
//! and is poked through a `tokio::sync::Notify` waker whenever the API
//! creates/toggles/deletes a task, so new timers fire on time.
//!
//! Persistence: one JSON file per task at `config/task_<id>.json`. Ids
//! are `<prefix>_<fnv1a8>` derived from the payload, so re-creating the
//! same task updates it in place instead of duplicating it. This store is
//! INDEPENDENT from the legacy `schedule_<videoid>.json` / 
//! `mp3_schedule_<videoid>.json` files (old endpoints + Downloads tab
//! keep using them; migration is a future step).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Accepted task kinds (the dispatcher in `run_task` must cover all).
pub const TASK_KINDS: [&str; 4] = ["youtube_subtitle", "youtube_mp3", "script", "command"];
/// Directory (relative to the project root) scanned for runnable `.py`
/// scripts + their optional `<stem>.manifest.json` descriptors.
pub const SCRIPTS_DIR: &str = "scripts";
/// Max params per script task and max param name/value length.
pub const MAX_PARAMS: usize = 20;
pub const MAX_PARAM_NAME: usize = 30;
pub const MAX_PARAM_VALUE: usize = 200;
/// Terminal-command tasks (run via `sh -c`).
pub const MAX_COMMAND_CHARS: usize = 500;
/// Accepted schedule modes.
pub const SCHEDULE_MODES: [&str; 3] = ["interval", "timer", "datetime"];
/// 1 year, in minutes — upper bound for `interval_minutes`.
pub const MAX_INTERVAL_MINUTES: u64 = 527_040;
/// Timer delays: 100 ms .. 10 years (ms).
pub const MIN_DELAY_MS: u64 = 100;
pub const MAX_DELAY_MS: u64 = 315_360_000_000;
/// Result messages are kept short (action log + UI rows).
pub const MAX_MESSAGE_CHARS: usize = 300;

/// Runs kept per task in `history` (newest first; older ones drop off).
pub const HISTORY_CAP: usize = 50;
/// Script argument limits.
pub const MAX_SCRIPT_ARGS: usize = 20;
pub const MAX_ARG_CHARS: usize = 200;

/// Current wall-clock time in epoch milliseconds (UTC).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// FNV-1a (32 bit) hex digest — stable, dependency-free payload fingerprint
/// used to derive deterministic task ids (same payload => same id => the
/// create endpoint updates the existing task instead of duplicating it).
pub fn fnv1a_hex(s: &str) -> String {
    let mut hash: u32 = 0x811c9dc5;
    for b in s.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(0x01000193);
    }
    format!("{:08x}", hash)
}

fn kind_prefix(kind: &str) -> &'static str {
    match kind {
        "youtube_subtitle" => "ytsub",
        "youtube_mp3" => "ytmp3",
        "command" => "cmd",
        _ => "script",
    }
}

/// A named input for script tasks (the dashboard renders one field per
/// param declared in the script's manifest; the engine passes them to the
/// script as `--name value` argv pairs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskParam {
    pub name: String,
    pub value: String,
}

/// One runnable script discovered in `scripts/` (GET /api/tasks/scripts).
#[derive(Debug, Clone, Serialize)]
pub struct ScriptInfo {
    /// Path relative to the project root ("scripts/check_website.py").
    pub path: String,
    /// Human label (manifest, else the file stem).
    pub label: String,
    pub description: String,
    /// Declared inputs for the dynamic UI form.
    pub params: Vec<serde_json::Value>,
}

/// Scan `scripts/` for `.py` files; each may ship a sidecar descriptor
/// `<stem>.manifest.json` = {label, description, params:[{name,label,
/// type,required,default,placeholder}]}. Malformed manifests are ignored
/// (the script stays runnable with no declared params).
pub fn list_scripts() -> Vec<ScriptInfo> {
    let dir = crate::project_root().join(SCRIPTS_DIR);
    let mut out = Vec::new();
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(_) => return out,
    };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else { continue };
        if p.extension().and_then(|s| s.to_str()) != Some("py") {
            continue;
        }
        let mut label = stem.to_string();
        let mut description = String::new();
        let mut params: Vec<serde_json::Value> = Vec::new();
        let manifest_path = p.with_file_name(format!("{}.manifest.json", stem));
        if let Ok(txt) = fs::read_to_string(&manifest_path) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) {
                label = v.get("label").and_then(|x| x.as_str()).unwrap_or(stem).to_string();
                description = v.get("description").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if let Some(ps) = v.get("params").and_then(|x| x.as_array()) {
                    params = ps.clone();
                }
            }
        }
        out.push(ScriptInfo {
            path: format!("{}/{}.py", SCRIPTS_DIR, stem),
            label,
            description,
            params,
        });
    }
    out
}

/// Validate a task id used in file names / URL path segments: `<prefix>_<8 hex>`.
/// Rejects anything that could escape the config dir via path traversal.
pub fn valid_task_file_id(id: &str) -> bool {
    let mut parts = id.split('_');
    let (Some(prefix), Some(suffix), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let prefix_ok = !prefix.is_empty()
        && prefix.len() <= 10
        && prefix.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let suffix_ok = suffix.len() == 8
        && suffix.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
    prefix_ok && suffix_ok
}

/// Trim to the first non-empty line, cap at `cap` chars (result-message
/// contract for script tasks: "un pequeño mensaje de resultado").
pub fn short_msg(s: &str, cap: usize) -> String {
    let line = s
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string();
    if line.chars().count() <= cap {
        return line;
    }
    line.chars().take(cap).collect()
}

/// A task definition as received by the API (before id/path resolution).
#[derive(Debug, Clone, Default)]
pub struct TaskSpec {
    pub kind: String,
    pub url: Option<String>,
    pub lang: String,
    pub format: String,
    pub audio_format: String,
    pub quality: String,
    pub script: Option<String>,
    pub args: Vec<String>,
    /// Named inputs for script tasks (passed as `--name value`).
    pub params: Vec<TaskParam>,
    /// Terminal command for `command` tasks (run via `sh -c`).
    pub command: Option<String>,
    /// Optional email notification: stored SMTP config id + recipient.
    pub notify_config_id: Option<String>,
    pub notify_to: Option<String>,
    pub schedule_mode: String,
    /// interval mode: period in minutes.
    pub interval_minutes: u64,
    /// timer mode: delay from creation, in ms.
    pub delay_ms: Option<u64>,
    /// datetime mode: absolute epoch-ms instant.
    pub run_at_ms: Option<u64>,
    /// interval mode (opcional): hora fija "HH:MM" — display + identidad;
    /// la fase se ancla con `first_due_ms` (la UI calcula ambos).
    pub at: Option<String>,
    /// interval mode (opcional): epoch-ms del primer disparo deseado. El
    /// ancla se fija a `first_due - periodo` para que las ocurrencias caigan
    /// siempre en esa hora (sin tz-math en el servidor).
    pub first_due_ms: Option<u64>,
    /// Política de recuperación de huecos vencidos (None = default "ejecutar").
    pub catch_up: Option<bool>,
}

/// Validate + canonicalise a script path: must exist, end in `.py`, contain
/// no control characters and live INSIDE the project root (defence in
/// depth, same spirit as the yt-dlp input validation).
pub fn resolve_script_path(script: &str) -> Result<PathBuf, String> {
    if script.is_empty() || script.chars().any(|c| c.is_control()) {
        return Err("Script path inválido".to_string());
    }
    if !script.ends_with(".py") {
        return Err("El script debe ser un archivo .py".to_string());
    }
    let root = crate::project_root();
    let p = Path::new(script);
    let abs = if p.is_absolute() { p.to_path_buf() } else { root.join(p) };
    let canon = abs
        .canonicalize()
        .map_err(|_| format!("Script no existe: {}", script))?;
    let root_canon = root
        .canonicalize()
        .map_err(|_| "Project root no resolvable".to_string())?;
    if !canon.starts_with(&root_canon) {
        return Err("El script debe estar dentro del proyecto".to_string());
    }
    Ok(canon)
}

fn check_text_field(name: &str, v: &str, max: usize) -> Result<(), String> {
    if v.chars().any(|c| c.is_control()) {
        return Err(format!("Campo '{}' contiene caracteres de control", name));
    }
    if v.chars().count() > max {
        return Err(format!("Campo '{}' demasiado largo (máx {})", name, max));
    }
    Ok(())
}

/// "HH:MM" estricto (2 dígitos, 00:00-23:59) — el formato que produce
/// `<input type="time">` y el único que acepta el campo `at`.
fn valid_hhmm(s: &str) -> bool {
    let Some((h, m)) = s.split_once(':') else { return false };
    let two = |p: &str| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit());
    two(h) && two(m) && h.parse::<u32>().unwrap_or(99) < 24 && m.parse::<u32>().unwrap_or(99) < 60
}

/// Validate a `TaskSpec` and build the persisted `PipelineTask`.
/// `now` is injected (epoch ms) so the function is deterministic in tests.
pub fn build_task(spec: &TaskSpec, now: u64, config_dir: &Path) -> Result<PipelineTask, String> {
    if !TASK_KINDS.contains(&spec.kind.as_str()) {
        return Err(format!(
            "kind inválido: '{}' (aceptados: {})",
            spec.kind,
            TASK_KINDS.join(", ")
        ));
    }
    if !SCHEDULE_MODES.contains(&spec.schedule_mode.as_str()) {
        return Err(format!(
            "schedule.mode inválido: '{}' (aceptados: {})",
            spec.schedule_mode,
            SCHEDULE_MODES.join(", ")
        ));
    }

    // ── payload validation (structural; YouTube semantics are validated
    //    by the HTTP layer with the existing yt-dlp validators) ──
    let mut url = None;
    if spec.kind.starts_with("youtube_") {
        let u = spec.url.as_deref().unwrap_or("").trim();
        check_text_field("url", u, 500)?;
        if u.is_empty() {
            return Err("url es obligatoria para tareas de YouTube".to_string());
        }
        url = Some(u.to_string());
    }
    check_text_field("lang", &spec.lang, 10)?;
    check_text_field("format", &spec.format, 10)?;
    check_text_field("audio_format", &spec.audio_format, 10)?;
    check_text_field("quality", &spec.quality, 10)?;

    let mut script = None;
    let mut args = Vec::new();
    let mut params = Vec::new();
    if spec.kind == "script" {
        let s = spec.script.as_deref().unwrap_or("").trim();
        if s.is_empty() {
            return Err("script es obligatorio para tareas de tipo script".to_string());
        }
        resolve_script_path(s)?; // existence + inside-project check
        script = Some(s.to_string());
        if spec.args.len() > MAX_SCRIPT_ARGS {
            return Err(format!("Máximo {} argumentos", MAX_SCRIPT_ARGS));
        }
        for a in &spec.args {
            if a.is_empty() || a.chars().count() > MAX_ARG_CHARS || a.chars().any(|c| c.is_control()) {
                return Err(format!("Argumento inválido (1..{} chars, sin controles): '{a}'", MAX_ARG_CHARS));
            }
            args.push(a.clone());
        }
        if spec.params.len() > MAX_PARAMS {
            return Err(format!("Máximo {} parámetros", MAX_PARAMS));
        }
        for p in &spec.params {
            let n = p.name.trim();
            if n.is_empty()
                || n.chars().count() > MAX_PARAM_NAME
                || !n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
            {
                return Err(format!(
                    "Nombre de parámetro inválido (1..{} chars, a-z 0-9 _ -): '{}'",
                    MAX_PARAM_NAME,
                    p.name
                ));
            }
            check_text_field(&format!("param '{}'", n), &p.value, MAX_PARAM_VALUE)?;
            params.push(TaskParam { name: n.to_string(), value: p.value.clone() });
        }
    }

    let mut command = None;
    if spec.kind == "command" {
        let c = spec.command.as_deref().unwrap_or("").trim();
        if c.is_empty() {
            return Err("command es obligatorio para tareas de tipo command".to_string());
        }
        check_text_field("command", c, MAX_COMMAND_CHARS)?;
        command = Some(c.to_string());
    }

    // Optional email notification: recipient validated with the same
    // checker as /api/smtp/send; the config id's existence is checked by
    // the HTTP layer (it owns the SMTP store).
    let mut notify_config_id = None;
    let mut notify_to = None;
    if let Some(cid) = spec.notify_config_id.as_deref().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let to = spec.notify_to.as_deref().unwrap_or("").trim();
        // One or many recipients (comma/semicolon separated, p.ej. la
        // libreta de contactos del dashboard); se guarda normalizada con ','.
        let addrs = crate::smtp::validate_recipient_list(to).map_err(|e| format!("notify: {}", e))?;
        check_text_field("notify_config_id", cid, 64)?;
        notify_config_id = Some(cid.to_string());
        notify_to = Some(addrs.join(","));
    } else if spec.notify_to.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
        // Correo de aviso exige elegir UNA credencial guardada (dropdown UI).
        return Err("notify_to requiere notify_config_id (credencial SMTP guardada)".to_string());
    }

    // ── schedule validation ──
    // Hora fija (2026-12-15): la UI envía `at` ("HH:MM") + `first_due_ms`
    // (epoch-ms de la próxima ocurrencia, calculado en el navegador). No hay
    // tz-math en el servidor: se desplaza el ancla para que
    // `interval_next_due_ms` caiga exactamente en `first_due_ms` y mantenga
    // esa fase para siempre (ancla + n·periodo, misma regla que antes).
    let at = spec
        .at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if at.is_some() != spec.first_due_ms.is_some() {
        return Err("at y first_due_ms deben enviarse juntos (la UI los calcula ambos)".to_string());
    }
    if spec.schedule_mode != "interval" && (at.is_some() || spec.first_due_ms.is_some()) {
        return Err("at/first_due_ms solo aplican en modo interval".to_string());
    }
    let mut anchor_ms = now;
    let (interval_minutes, run_at_ms) = match spec.schedule_mode.as_str() {
        "interval" => {
            if spec.interval_minutes < 1 || spec.interval_minutes > MAX_INTERVAL_MINUTES {
                return Err(format!(
                    "interval_minutes debe estar entre 1 y {}",
                    MAX_INTERVAL_MINUTES
                ));
            }
            if let Some(a) = at.as_deref() {
                if !valid_hhmm(a) {
                    return Err(format!("at inválido: '{}' (formato HH:MM, 00:00-23:59)", a));
                }
            }
            if let Some(fd) = spec.first_due_ms {
                if fd <= now {
                    return Err("first_due_ms debe ser una fecha/hora futura".to_string());
                }
                if fd > now.saturating_add(MAX_DELAY_MS) {
                    return Err("first_due_ms demasiado lejano (máx 10 años)".to_string());
                }
                anchor_ms = fd.saturating_sub(spec.interval_minutes.saturating_mul(60_000));
            }
            (spec.interval_minutes, None)
        }
        "timer" => {
            let delay = spec.delay_ms.ok_or("delay_ms es obligatorio en modo timer")?;
            if !(MIN_DELAY_MS..=MAX_DELAY_MS).contains(&delay) {
                return Err(format!(
                    "delay_ms debe estar entre {} y {} (100 ms .. 10 años)",
                    MIN_DELAY_MS, MAX_DELAY_MS
                ));
            }
            (0, Some(now.saturating_add(delay)))
        }
        _ => {
            // datetime
            let at = spec.run_at_ms.ok_or("run_at_ms es obligatorio en modo datetime")?;
            if at <= now {
                return Err("run_at_ms debe ser una fecha/hora futura".to_string());
            }
            if at > now.saturating_add(MAX_DELAY_MS) {
                return Err("run_at_ms demasiado lejano (máx 10 años)".to_string());
            }
            (0, Some(at))
        }
    };

    // ── deterministic id from the payload ──
    // The schedule is part of the identity: the same script/URL with two
    // different schedules must coexist as separate tasks (2026-12-15 probe
    // finding); an identical payload+schedule still updates in place.
    let sched_key = match (spec.schedule_mode.as_str(), spec.delay_ms, run_at_ms) {
        ("interval", _, _) => match at.as_deref() {
            // La hora forma parte de la identidad: la misma tarea a las 06:00
            // y a las 14:00 debe coexistir; re-crear la misma hora la actualiza.
            Some(a) => format!("i{}@{}", interval_minutes, a),
            None => format!("i{}", interval_minutes),
        },
        (_, Some(d), _) => format!("t{}", d),
        (_, _, Some(r)) => format!("d{}", r),
        _ => String::new(),
    };
    let seed = format!(
        "{}|{}|{}|{}|{}|{}|{}|{:?}|{}|{:?}|{}|{}|{}",
        spec.kind,
        url.as_deref().unwrap_or(""),
        spec.lang, spec.format, spec.audio_format, spec.quality,
        script.as_deref().unwrap_or(""),
        args,
        sched_key,
        params,
        command.as_deref().unwrap_or(""),
        notify_config_id.as_deref().unwrap_or(""),
        notify_to.as_deref().unwrap_or("")
    );
    let task_id = format!("{}_{}", kind_prefix(&spec.kind), fnv1a_hex(&seed));

    Ok(PipelineTask {
        task_id: task_id.clone(),
        kind: spec.kind.clone(),
        url,
        lang: spec.lang.clone(),
        format: spec.format.clone(),
        audio_format: spec.audio_format.clone(),
        quality: spec.quality.clone(),
        script,
        args,
        params,
        command,
        notify_config_id,
        notify_to,
        schedule_mode: spec.schedule_mode.clone(),
        interval_minutes,
        run_at_ms,
        enabled: true,
        completed: false,
        catch_up: spec.catch_up.unwrap_or(true),
        at,
        created_at_ms: anchor_ms,
        last_run_ms: None,
        last_result: None,
        last_exit_code: None,
        history: Vec::new(),
        config_path: config_dir.join(format!("task_{}.json", task_id)).to_string_lossy().to_string(),
    })
}

/// A persisted pipeline task (config/task_<id>.json).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineTask {
    pub task_id: String,
    pub kind: String,
    // ── payload: YouTube ──
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub audio_format: String,
    #[serde(default)]
    pub quality: String,
    // ── payload: script ──
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// Named inputs (script kind), passed to the script as --name value.
    #[serde(default)]
    pub params: Vec<TaskParam>,
    /// Terminal command (command kind), run via `sh -c`.
    #[serde(default)]
    pub command: Option<String>,
    // ── payload: email notification ──
    #[serde(default)]
    pub notify_config_id: Option<String>,
    #[serde(default)]
    pub notify_to: Option<String>,
    // ── schedule ──
    pub schedule_mode: String,
    #[serde(default)]
    pub interval_minutes: u64,
    /// Epoch ms for one-shot modes (timer/datetime).
    #[serde(default)]
    pub run_at_ms: Option<u64>,
    /// Hora fija "HH:MM" opcional (tareas cíclicas creadas con hora elegida).
    /// La fase vive en `created_at_ms` (ancla); esto es solo display +
    /// metadata. Los task_*.json antiguos cargan igual (serde default).
    #[serde(default)]
    pub at: Option<String>,
    // ── state ──
    pub enabled: bool,
    /// One-shot tasks set this after firing (they never run again).
    #[serde(default)]
    pub completed: bool,
    /// Catch-up policy (2026-12-15): true (default) = un slot vencido durante
    /// una detención del servidor se ejecuta al reanudar; false = el scheduler
    /// consume el ciclo sin ejecutar (queda registrado en el action log).
    #[serde(default = "default_catch_up")]
    pub catch_up: bool,
    pub created_at_ms: u64,
    #[serde(default)]
    pub last_run_ms: Option<u64>,
    #[serde(default)]
    pub last_result: Option<String>,
    #[serde(default)]
    pub last_exit_code: Option<i32>,
    /// Full run history (newest first, capped at HISTORY_CAP entries).
    #[serde(default)]
    pub history: Vec<TaskRunRecord>,
    pub config_path: String,
}

/// One recorded execution of a task (persisted inside the task JSON).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskRunRecord {
    pub ts_ms: u64,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub message: String,
    /// "programada" (scheduler) or "manual" (▶ ejecutar ahora).
    #[serde(default)]
    pub source: String,
}

fn default_catch_up() -> bool { true }

/// Tolerancia para considerar un hueco "perdido" (servidor detenido o
/// bloqueado): un vencimiento superado en más de esto NO es "llegó tarde"
/// sino que lo salta una tarea con `catch_up=false`. La latencia normal de
/// disparo del scheduler es ≤ 5 s, así que en marcha esto nunca aplica.
pub const CATCH_UP_GRACE_MS: u64 = 5 * 60_000;

impl PipelineTask {
    /// Next due instant (epoch ms) for an interval task. ANCLADO a la
    /// creación (2026-12-15): las ocurrencias son `created_at + n*period`.
    /// Una ejecución tardía o manual ya no desplaza la fase — una tarea
    /// diaria de las 09:00 sigue a las 09:00 pase lo que pase. Sin
    /// ejecuciones aún, el primer disparo es un periodo completo después
    /// de la creación (nunca inmediato).
    pub fn interval_next_due_ms(&self) -> u64 {
        let period = self.interval_minutes.saturating_mul(60_000);
        if period == 0 {
            return u64::MAX;
        }
        let anchor = self.created_at_ms;
        match self.last_run_ms {
            None => anchor.saturating_add(period),
            Some(last) if last <= anchor => anchor.saturating_add(period),
            Some(last) => anchor.saturating_add(((last - anchor) / period + 1).saturating_mul(period)),
        }
    }

    /// True cuando el vencimiento ya pasó hace MÁS que `grace_ms`: el
    /// scheduler no estaba vivo (o iba bloqueado) cuando tocaba el slot.
    /// Con `catch_up=false` el scheduler consume el hueco sin ejecutar.
    pub fn is_missed(&self, now: u64, grace_ms: u64) -> bool {
        if !self.enabled || self.completed {
            return false;
        }
        match self.schedule_mode.as_str() {
            "interval" => {
                self.interval_minutes > 0
                    && now.saturating_sub(self.interval_next_due_ms()) > grace_ms
            }
            "timer" | "datetime" => {
                self.run_at_ms.map(|ms| now.saturating_sub(ms) > grace_ms).unwrap_or(false)
            }
            _ => false,
        }
    }

    /// Next future deadline (epoch ms) relevant for waking the scheduler,
    /// or None when the task will never fire on its own.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        if !self.enabled || self.completed {
            return None;
        }
        match self.schedule_mode.as_str() {
            "interval" => {
                if self.interval_minutes > 0 { Some(self.interval_next_due_ms()) } else { None }
            }
            "timer" | "datetime" => self.run_at_ms,
            _ => None,
        }
    }
}

/// Pure due-check used by the scheduler loop (and unit-tested).
/// Interval tasks respect `interval_minutes`; timer/datetime tasks fire
/// once at `run_at_ms` and then stay `completed`.
pub fn task_is_due(task: &PipelineTask, now: u64) -> bool {
    if !task.enabled || task.completed {
        return false;
    }
    match task.schedule_mode.as_str() {
        "interval" => task.interval_minutes > 0 && now >= task.interval_next_due_ms(),
        "timer" | "datetime" => task.run_at_ms.map(|ms| now >= ms).unwrap_or(false),
        _ => false,
    }
}

/// Earliest deadline across tasks (for deadline-driven sleeps).
pub fn next_wakeup_ms(tasks: &[PipelineTask], _now: u64) -> Option<u64> {
    tasks.iter().filter_map(|t| t.next_deadline_ms()).min()
}

/// Result of executing a task: success flag, short message and (for script
/// tasks) the process exit code.
#[derive(Debug, Clone)]
pub struct TaskOutcome {
    pub success: bool,
    pub message: String,
    pub exit_code: Option<i32>,
}

/// Run a console `.py` script task. Contract: exit code 0 = success; the
/// first non-empty stdout line becomes the result message (stderr's first
/// line on failure, prefixed with the exit code). Interpreter resolution
/// reuses the pipeline's cascade ($HEARTBEAT_PYTHON → .venv → python3).
pub fn run_script(task: &PipelineTask) -> TaskOutcome {
    let script_rel = task.script.as_deref().unwrap_or("");
    let abs = match resolve_script_path(script_rel) {
        Ok(p) => p,
        Err(e) => {
            return TaskOutcome { success: false, message: e, exit_code: None };
        }
    };
    let py = crate::pipeline::resolve_python();
    let root = crate::project_root();
    let mut cmd = Command::new(&py);
    cmd.arg(&abs).current_dir(&root).env("HEARTBEAT_PROJECT_ROOT", &root);
    for a in &task.args {
        cmd.arg(a);
    }
    // Named inputs from the dashboard form: `--name value` (argparse-style).
    for p in &task.params {
        cmd.arg(format!("--{}", p.name));
        cmd.arg(&p.value);
    }
    match cmd.output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            let code = out.status.code().unwrap_or(-1);
            if out.status.success() {
                TaskOutcome {
                    success: true,
                    message: {
                        let m = short_msg(&stdout, MAX_MESSAGE_CHARS);
                        if m.is_empty() { "(sin salida)".to_string() } else { m }
                    },
                    exit_code: Some(code),
                }
            } else {
                let detail = short_msg(&stderr, MAX_MESSAGE_CHARS);
                let detail = if detail.is_empty() { short_msg(&stdout, MAX_MESSAGE_CHARS) } else { detail };
                // Server-side detail (absolute paths, tracebacks) stays in
                // the log; clients get the short contract message.
                eprintln!("[tasks] script {} failed ({}): {}", script_rel, out.status, stderr.trim());
                TaskOutcome {
                    success: false,
                    message: format!("exit {}: {}", code, detail),
                    exit_code: Some(code),
                }
            }
        }
        Err(e) => TaskOutcome {
            success: false,
            message: format!("No se pudo ejecutar el interpreter: {}", e),
            exit_code: None,
        },
    }
}

/// Run a terminal-command task (`sh -c <command>`). Same short-result
/// contract as script tasks: exit code 0 = success, first non-empty stdout
/// line becomes the message (stderr's first line on failure).
pub fn run_command(task: &PipelineTask) -> TaskOutcome {
    let c = task.command.as_deref().unwrap_or("");
    let root = crate::project_root();
    let out = Command::new("/bin/sh")
        .arg("-c")
        .arg(c)
        .current_dir(&root)
        .env("HEARTBEAT_PROJECT_ROOT", &root)
        .output();
    match out {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            let code = out.status.code().unwrap_or(-1);
            if out.status.success() {
                TaskOutcome {
                    success: true,
                    message: {
                        let m = short_msg(&stdout, MAX_MESSAGE_CHARS);
                        if m.is_empty() { "(sin salida)".to_string() } else { m }
                    },
                    exit_code: Some(code),
                }
            } else {
                let detail = short_msg(&stderr, MAX_MESSAGE_CHARS);
                let detail = if detail.is_empty() { short_msg(&stdout, MAX_MESSAGE_CHARS) } else { detail };
                eprintln!("[tasks] command {} failed ({}): {}", c, out.status, stderr.trim());
                TaskOutcome { success: false, message: format!("exit {}: {}", code, detail), exit_code: Some(code) }
            }
        }
        Err(e) => TaskOutcome { success: false, message: format!("No se pudo ejecutar sh: {}", e), exit_code: None },
    }
}

/// Dispatch a task to its runner. YouTube kinds go through the yt-dlp
/// pipeline manager; `script` kinds run as console processes; `command`
/// kinds run via `sh -c`. Unknown kinds fail gracefully (the HTTP layer
/// validates before creating).
pub fn run_task(task: &PipelineTask, mgr: &crate::pipeline::YoutubePipelineManager) -> TaskOutcome {
    match task.kind.as_str() {
        "youtube_subtitle" => {
            let r = mgr.download_subtitles(
                task.url.as_deref().unwrap_or(""),
                &task.lang,
                &task.format,
            );
            if r.success {
                let where_ = r.subtitle_path.as_deref().unwrap_or("");
                TaskOutcome { success: true, message: format!("subtitle ok: {} ({})", r.title.as_deref().unwrap_or("?"), if where_.is_empty() { r.language.clone() } else { where_.to_string() }), exit_code: None }
            } else {
                TaskOutcome { success: false, message: r.error.unwrap_or_else(|| "Error de subtítulos".to_string()), exit_code: None }
            }
        }
        "youtube_mp3" => {
            let r = mgr.download_mp3(
                task.url.as_deref().unwrap_or(""),
                &task.audio_format,
                &task.quality,
            );
            if r.success {
                TaskOutcome { success: true, message: format!("audio ok: {} ({:.2} MB)", r.title.as_deref().unwrap_or("?"), r.file_size_mb.unwrap_or(0.0)), exit_code: None }
            } else {
                TaskOutcome { success: false, message: r.error.unwrap_or_else(|| "Error de audio".to_string()), exit_code: None }
            }
        }
        "script" => run_script(task),
        "command" => {
            // Round 5 (S2): task-run shells go to the same audit log as
            // /api/shell/execute, tagged with the originating task id.
            let out = run_command(task);
            crate::audit_shell(
                task.command.as_deref().unwrap_or(""),
                out.exit_code.unwrap_or(-1),
                &format!("task:{}", task.task_id),
            );
            out
        }
        other => TaskOutcome {
            success: false,
            message: format!("kind desconocido: {}", other),
            exit_code: None,
        },
    }
}

/// Task list response.
#[derive(Debug, Clone, Serialize)]
pub struct TaskListView {
    pub tasks: Vec<PipelineTask>,
    pub total: usize,
}

/// File-backed store: one JSON per task under config/task_<id>.json.
/// `TaskStore::at(dir)` makes it testable without touching the real config.
pub struct TaskStore {
    dir: PathBuf,
}

impl TaskStore {
    pub fn new() -> Self {
        Self::at(crate::project_root().join("config"))
    }

    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path_for(&self, task_id: &str) -> Result<PathBuf, String> {
        if !valid_task_file_id(task_id) {
            return Err(format!("Invalid task id: '{}'", task_id));
        }
        Ok(self.dir.join(format!("task_{}.json", task_id)))
    }

    /// Escritura atómica: escribir a `<path>.tmp` y hacer rename.
    /// Un crash a mitad de escritura nunca deja el JSON de la tarea corrupto.
    fn write_atomic(&self, path: &Path, contents: &str) -> Result<(), String> {
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| "Ruta de tarea inválida".to_string())?;
        let tmp = path.with_file_name(format!("{}.tmp", file_name));
        fs::write(&tmp, contents).map_err(|_| "Escritura fallida".to_string())?;
        fs::rename(&tmp, path).map_err(|_| "Escritura fallida".to_string())
    }

    pub fn save(&self, task: &PipelineTask) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|_| "No se puede crear config/".to_string())?;
        let path = self.path_for(&task.task_id)?;
        let json = serde_json::to_string_pretty(task).map_err(|_| "Serialización fallida".to_string())?;
        self.write_atomic(&path, &json)?;
        Ok(())
    }

    /// All tasks, oldest first (stable UI ordering).
    pub fn list(&self) -> TaskListView {
        let mut tasks = Vec::new();
        let rd = match fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(_) => return TaskListView { tasks, total: 0 },
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let is_task_file = path.extension().and_then(|s| s.to_str()) == Some("json")
                && path.file_stem().and_then(|s| s.to_str()).map(|s| s.starts_with("task_")).unwrap_or(false);
            if !is_task_file {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(task) = serde_json::from_str::<PipelineTask>(&content) {
                    tasks.push(task);
                }
            }
        }
        tasks.sort_by_key(|t| (t.created_at_ms, t.task_id.clone()));
        let total = tasks.len();
        TaskListView { tasks, total }
    }

    pub fn get(&self, task_id: &str) -> Result<PipelineTask, String> {
        let path = self.path_for(task_id)?;
        let content = fs::read_to_string(&path).map_err(|_| "Task not found".to_string())?;
        serde_json::from_str(&content).map_err(|_| "Invalid task config".to_string())
    }

    /// Enable/disable. Re-enabling a COMPLETED one-shot task is rejected
    /// (it would never fire again): delete or recreate it instead.
    pub fn set_enabled(&self, task_id: &str, enabled: bool) -> Result<PipelineTask, String> {
        let task = self.get(task_id)?;
        if enabled && task.completed && task.schedule_mode != "interval" {
            return Err("La tarea ya se completó (one-shot): elimínala o recreate para reprogramar".to_string());
        }
        let path = self.path_for(task_id)?;
        let mut value: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap_or_default())
            .map_err(|_| "Invalid task config".to_string())?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert("enabled".to_string(), serde_json::Value::Bool(enabled));
        }
        let updated = serde_json::to_string_pretty(&value).map_err(|_| "Serialización fallida".to_string())?;
        self.write_atomic(&path, &updated)?;
        serde_json::from_str(&updated).map_err(|_| "Invalid task config".to_string())
    }

    pub fn delete(&self, task_id: &str) -> Result<(), String> {
        let path = self.path_for(task_id)?;
        fs::remove_file(&path).map_err(|_| "Task not found".to_string())
    }

    /// Interval task ran: record the attempt time (next due = last + period).
    pub fn mark_interval_run(&self, task_id: &str, now: u64) -> Result<(), String> {
        self.patch_json(task_id, |obj| {
            obj.insert("last_run_ms".to_string(), serde_json::Value::Number(now.into()));
        })
    }

    /// One-shot task fired: mark completed BEFORE/AFTER running is decided
    /// by the caller (mark before => crash-safe); this records the outcome.
    pub fn mark_completed_run(&self, task_id: &str, now: u64, outcome: &TaskOutcome) -> Result<(), String> {
        let result = outcome.message.chars().take(MAX_MESSAGE_CHARS).collect::<String>();
        let code = outcome.exit_code;
        self.patch_json(task_id, move |obj| {
            obj.insert("completed".to_string(), serde_json::Value::Bool(true));
            obj.insert("last_run_ms".to_string(), serde_json::Value::Number(now.into()));
            obj.insert("last_result".to_string(), serde_json::Value::String(result));
            if let Some(c) = code {
                obj.insert("last_exit_code".to_string(), serde_json::Value::Number(c.into()));
            }
        })
    }

    /// Set `completed=true` without an outcome yet (pre-run crash guard).
    pub fn mark_completed(&self, task_id: &str) -> Result<(), String> {
        self.patch_json(task_id, |obj| {
            obj.insert("completed".to_string(), serde_json::Value::Bool(true));
        })
    }

    /// Append one execution to the task's history (newest first, capped at
    /// HISTORY_CAP). Called after every run — scheduled or manual.
    pub fn append_history(&self, task_id: &str, now: u64, outcome: &TaskOutcome, source: &str) -> Result<(), String> {
        let message = outcome.message.chars().take(MAX_MESSAGE_CHARS).collect::<String>();
        let code = outcome.exit_code;
        self.patch_json(task_id, move |obj| {
            let mut hist = obj
                .get("history")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let rec = serde_json::json!({
                "ts_ms": now,
                "exit_code": code,
                "message": message,
                "source": source,
            });
            hist.insert(0, rec);
            hist.truncate(HISTORY_CAP);
            obj.insert("history".to_string(), serde_json::Value::Array(hist));
        })
    }

    fn patch_json(&self, task_id: &str, f: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>)) -> Result<(), String> {
        let path = self.path_for(task_id)?;
        let content = fs::read_to_string(&path).map_err(|_| "Task not found".to_string())?;
        let mut value: serde_json::Value = serde_json::from_str(&content).map_err(|_| "Invalid task config".to_string())?;
        if let Some(obj) = value.as_object_mut() {
            f(obj);
        }
        let updated = serde_json::to_string_pretty(&value).map_err(|_| "Serialización fallida".to_string())?;
        self.write_atomic(&path, &updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: &str, mode: &str) -> TaskSpec {
        TaskSpec {
            kind: kind.to_string(),
            schedule_mode: mode.to_string(),
            ..Default::default()
        }
    }

    fn tmp_store(name: &str) -> (TaskStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("hb_tasks_test_{}_{}", name, now_ms()));
        fs::create_dir_all(&dir).unwrap();
        (TaskStore::at(dir.clone()), dir)
    }

    fn sample_task(id: &str, mode: &str, now: u64) -> PipelineTask {
        PipelineTask {
            task_id: id.to_string(),
            kind: "script".to_string(),
            url: None,
            lang: String::new(),
            format: String::new(),
            audio_format: String::new(),
            quality: String::new(),
            script: Some("x.py".to_string()),
            args: vec![],
            params: vec![],
            command: None,
            notify_config_id: None,
            notify_to: None,
            schedule_mode: mode.to_string(),
            interval_minutes: if mode == "interval" { 60 } else { 0 },
            run_at_ms: if mode == "interval" { None } else { Some(now + 5_000) },
            at: None,
            enabled: true,
            completed: false,
            catch_up: true,
            created_at_ms: now,
            last_run_ms: None,
            last_result: None,
            last_exit_code: None,
            history: Vec::new(),
            config_path: String::new(),
        }
    }

    // ── hora fija en tareas cíclicas (at + first_due_ms) ──

    #[test]
    fn interval_fixed_time_anchors_phase() {
        let now = 1_765_795_200_000u64;
        let fd = now + 3_600_000;
        let s = TaskSpec {
            kind: "command".into(),
            command: Some("echo test".into()),
            schedule_mode: "interval".into(),
            interval_minutes: 1440,
            at: Some("06:00".into()),
            first_due_ms: Some(fd),
            ..Default::default()
        };
        let t = build_task(&s, now, std::path::Path::new("/tmp")).unwrap();
        // El ancla se desplaza para que el primer disparo caiga en `fd`…
        assert_eq!(t.created_at_ms, fd - 86_400_000);
        assert_eq!(t.interval_next_due_ms(), fd);
        assert_eq!(t.at.as_deref(), Some("06:00"));
        // …y la fase persiste tras ejecutarse.
        let mut t2 = t.clone();
        t2.last_run_ms = Some(fd);
        assert_eq!(t2.interval_next_due_ms(), fd + 86_400_000);
    }

    #[test]
    fn interval_fixed_time_identity() {
        let now = 1_765_795_200_000u64;
        let mk = |at: Option<&str>| TaskSpec {
            kind: "command".into(),
            command: Some("echo test".into()),
            schedule_mode: "interval".into(),
            interval_minutes: 1440,
            at: at.map(Into::into),
            first_due_ms: at.map(|_| now + 60_000),
            ..Default::default()
        };
        let a = build_task(&mk(Some("06:00")), now, std::path::Path::new("/tmp")).unwrap();
        let b = build_task(&mk(Some("14:00")), now, std::path::Path::new("/tmp")).unwrap();
        let c = build_task(&mk(None), now, std::path::Path::new("/tmp")).unwrap();
        let a2 = build_task(&mk(Some("06:00")), now + 999, std::path::Path::new("/tmp")).unwrap();
        assert_ne!(a.task_id, b.task_id); // distinta hora ⇒ coexisten
        assert_eq!(a.task_id, a2.task_id); // misma hora ⇒ actualiza in situ
        assert_ne!(a.task_id, c.task_id); // legacy (sin at) conserva su id
    }

    #[test]
    fn interval_fixed_time_validation() {
        let now = 1_765_795_200_000u64;
        let base = |at: Option<&str>, fd: Option<u64>| TaskSpec {
            kind: "command".into(),
            command: Some("echo test".into()),
            schedule_mode: "interval".into(),
            interval_minutes: 1440,
            at: at.map(Into::into),
            first_due_ms: fd,
            ..Default::default()
        };
        let p = std::path::Path::new("/tmp");
        assert!(build_task(&base(Some("25:00"), Some(now + 60_000)), now, p).is_err());
        assert!(build_task(&base(Some("6:00"), Some(now + 60_000)), now, p).is_err()); // 2 dígitos
        assert!(build_task(&base(Some("06:00"), None), now, p).is_err()); // van emparejados
        assert!(build_task(&base(None, Some(now + 60_000)), now, p).is_err()); // van emparejados
        assert!(build_task(&base(Some("06:00"), Some(now)), now, p).is_err()); // debe ser futura
        let mut s = base(Some("06:00"), Some(now + 60_000));
        s.schedule_mode = "datetime".into();
        assert!(build_task(&s, now, p).is_err()); // solo modo interval
        assert!(build_task(&base(None, None), now, p).is_ok()); // interval legacy intacto
    }

    #[test]
    fn store_history_appends_newest_first_and_caps() {
        let (store, dir) = tmp_store("hist");
        let now = now_ms();
        let mut t = sample_task("script_beef0001", "interval", now);
        t.config_path = store.path_for(&t.task_id).unwrap().to_string_lossy().to_string();
        store.save(&t).unwrap();

        let ok = TaskOutcome { success: true, message: "todo ok".to_string(), exit_code: Some(0) };
        let bad = TaskOutcome { success: false, message: "falló".to_string(), exit_code: Some(1) };
        store.append_history(&t.task_id, now + 1, &ok, "programada").unwrap();
        store.append_history(&t.task_id, now + 2, &bad, "manual").unwrap();

        let t = store.get(&t.task_id).unwrap();
        assert_eq!(t.history.len(), 2);
        assert_eq!(t.history[0].message, "falló"); // newest first
        assert_eq!(t.history[0].source, "manual");
        assert_eq!(t.history[0].exit_code, Some(1));
        assert_eq!(t.history[1].message, "todo ok");
        assert_eq!(t.history[1].source, "programada");

        // Cap: HISTORY_CAP entradas máximo, siempre las más recientes.
        for i in 0..(HISTORY_CAP + 5) {
            store.append_history(&t.task_id, now + 100 + i as u64, &ok, "programada").unwrap();
        }
        let t = store.get(&t.task_id).unwrap();
        assert_eq!(t.history.len(), HISTORY_CAP);
        assert_eq!(t.history[0].ts_ms, now + 100 + (HISTORY_CAP + 4) as u64);

        // Legacy JSON sin el campo `history` sigue cargando.
        let dir2 = dir.clone();
        let path = dir2.join(format!("task_{}.json", t.task_id));
        let mut v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("history");
        fs::write(&path, serde_json::to_string(&v).unwrap()).unwrap();
        let t = store.get(&t.task_id).unwrap();
        assert!(t.history.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_task_command_and_params() {
        let dir = std::env::temp_dir();
        let now = 1_000_000u64;

        // command ok
        let mut s = spec("command", "interval");
        s.command = Some("echo hola".to_string());
        s.interval_minutes = 60;
        let t = build_task(&s, now, &dir).unwrap();
        assert!(t.task_id.starts_with("cmd_"));
        assert_eq!(t.command.as_deref(), Some("echo hola"));

        // command obligatorio
        let mut s2 = spec("command", "interval");
        s2.interval_minutes = 60;
        assert!(build_task(&s2, now, &dir).is_err());

        // params: nombre válido/inválido y valor con control
        let mut s3 = spec("script", "interval");
        s3.script = Some("scripts/check_website.py".to_string());
        s3.interval_minutes = 60;
        s3.params = vec![TaskParam { name: "url".into(), value: "https://x.dev".into() }];
        let t3 = build_task(&s3, now, &dir).unwrap();
        assert_eq!(t3.params.len(), 1);
        let mut bad = s3.clone();
        bad.params = vec![TaskParam { name: "url x".into(), value: "v".into() }];
        assert!(build_task(&bad, now, &dir).is_err());
        let mut bad2 = s3.clone();
        bad2.params = vec![TaskParam { name: "url".into(), value: "a\u{0003}b".into() }];
        assert!(build_task(&bad2, now, &dir).is_err());

        // mismos params+horario => mismo id; distinto valor => id distinto
        let id_a = build_task(&s3, now, &dir).unwrap().task_id;
        let id_b = build_task(&s3, now + 9_999_999, &dir).unwrap().task_id;
        assert_eq!(id_a, id_b);
        let mut s4 = s3.clone();
        s4.params = vec![TaskParam { name: "url".into(), value: "https://otro.dev".into() }];
        assert_ne!(build_task(&s4, now, &dir).unwrap().task_id, id_a);
    }

    #[test]
    fn build_task_notify_validation() {
        let dir = std::env::temp_dir();
        let now = 1_000_000u64;
        let mut s = spec("command", "interval");
        s.command = Some("true".to_string());
        s.interval_minutes = 60;

        // notify sin config_id => error; sin 'to' => error; válido => ok
        let mut n1 = s.clone();
        n1.notify_to = Some("a@b.c".to_string());
        assert!(build_task(&n1, now, &dir).is_err());
        let mut n2 = s.clone();
        n2.notify_config_id = Some("cfg1".to_string());
        assert!(build_task(&n2, now, &dir).is_err());
        let mut n3 = s.clone();
        n3.notify_config_id = Some("cfg1".to_string());
        n3.notify_to = Some("no-email".to_string());
        assert!(build_task(&n3, now, &dir).is_err());
        let mut n4 = s.clone();
        n4.notify_config_id = Some("cfg1".to_string());
        n4.notify_to = Some("user@example.com".to_string());
        let t = build_task(&n4, now, &dir).unwrap();
        assert_eq!(t.notify_to.as_deref(), Some("user@example.com"));
    }

    #[test]
    fn build_task_notify_accepts_recipient_list() {
        let dir = std::env::temp_dir();
        let now = 1_000_000u64;
        let mut s = spec("command", "interval");
        s.command = Some("true".to_string());
        s.interval_minutes = 60;
        s.notify_config_id = Some("cfg1".to_string());

        // Lista separada por ',' y ';' con duplicado => normalizada a ','.
        let mut t1 = s.clone();
        // 'a@b.c' repetido y 'D@E.F' duplicando en mayúsculas => se deduplican,
        // quedando la primera escritura de cada dirección.
        t1.notify_to = Some(" a@b.c ; D@E.F ,a@b.c, z@y.x ".to_string());
        let task = build_task(&t1, now, &dir).unwrap();
        assert_eq!(task.notify_to.as_deref(), Some("a@b.c,D@E.F,z@y.x"));

        // Lista con un elemento inválido => error.
        let mut t2 = s.clone();
        t2.notify_to = Some("a@b.c, not-an-email".to_string());
        assert!(build_task(&t2, now, &dir).is_err());
    }

    #[test]
    fn fnv_ids_are_deterministic_and_wellformed() {
        let a = fnv1a_hex("abc|def");
        let b = fnv1a_hex("abc|def");
        let c = fnv1a_hex("abc|deF");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 8);
        assert!(a.chars().all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()));
    }

    #[test]
    fn task_file_id_rejects_traversal() {
        assert!(valid_task_file_id("script_1a2b3c4d"));
        assert!(valid_task_file_id("ytsub_deadbeef"));
        assert!(!valid_task_file_id("../../etc"));
        assert!(!valid_task_file_id("script_1a2b3c4"));   // 7 hex
        assert!(!valid_task_file_id("script_1a2b3c4dd")); // 9 hex
        assert!(!valid_task_file_id("SCRIPT_1a2b3c4d"));  // uppercase prefix
        assert!("script_1a2b3c4d".split('_').next().unwrap().chars().all(|c| c.is_ascii_lowercase()));
    }

    #[test]
    fn build_task_rejects_bad_kind_and_mode() {
        let dir = std::env::temp_dir();
        let mut s = spec("cron", "interval");
        assert!(build_task(&s, 0, &dir).is_err());
        s = spec("script", "monthly");
        assert!(build_task(&s, 0, &dir).is_err());
    }

    #[test]
    fn build_task_interval_timer_datetime() {
        let dir = std::env::temp_dir();
        let now = 1_000_000u64;

        // interval ok, no run_at
        let mut s = spec("script", "interval");
        s.script = Some("Cargo.toml".to_string()); // replaced below by real file check
        s.interval_minutes = 1440;
        // script kind requires an existing .py inside the project: use one
        let probe = crate::project_root().join("target").join("tasks_unit_probe.py");
        fs::write(&probe, "print('ok')").unwrap();
        s.script = Some(probe.to_string_lossy().to_string());
        let t = build_task(&s, now, &dir).unwrap();
        assert_eq!(t.interval_minutes, 1440);
        assert_eq!(t.run_at_ms, None);
        assert!(t.task_id.starts_with("script_"));

        // interval out of range
        s.interval_minutes = 0;
        assert!(build_task(&s, now, &dir).is_err());
        s.interval_minutes = MAX_INTERVAL_MINUTES + 1;
        assert!(build_task(&s, now, &dir).is_err());

        // timer: run_at = now + delay
        let mut s2 = spec("script", "timer");
        s2.script = s.script.clone();
        s2.delay_ms = Some(5_000);
        let t2 = build_task(&s2, now, &dir).unwrap();
        assert_eq!(t2.run_at_ms, Some(now + 5_000));
        s2.delay_ms = Some(MIN_DELAY_MS - 1);
        assert!(build_task(&s2, now, &dir).is_err());

        // datetime: must be in the future
        let mut s3 = spec("script", "datetime");
        s3.script = s.script.clone();
        s3.run_at_ms = Some(now - 1);
        assert!(build_task(&s3, now, &dir).is_err());
        s3.run_at_ms = Some(now + 60_000);
        let t3 = build_task(&s3, now, &dir).unwrap();
        assert_eq!(t3.run_at_ms, Some(now + 60_000));

        // deterministic ids: same payload => same id (update in place)
        let ta = build_task(&s3, now, &dir).unwrap();
        let tb = build_task(&s3, now + 999, &dir).unwrap();
        assert_eq!(ta.task_id, tb.task_id);

        let _ = fs::remove_file(&probe);
    }

    #[test]
    fn build_task_youtube_requires_url() {
        let dir = std::env::temp_dir();
        let mut s = spec("youtube_subtitle", "interval");
        s.interval_minutes = 60;
        assert!(build_task(&s, 0, &dir).is_err());
        s.url = Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string());
        s.lang = "es".to_string();
        s.format = "srt".to_string();
        let t = build_task(&s, 0, &dir).unwrap();
        assert!(t.task_id.starts_with("ytsub_"));
        assert_eq!(t.url.as_deref(), Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
    }

    #[test]
    fn store_roundtrip_toggle_complete_delete() {
        let (store, dir) = tmp_store("rt");
        let now = now_ms();
        let mut t = sample_task("script_aabbccdd", "datetime", now);
        t.config_path = store.path_for(&t.task_id).unwrap().to_string_lossy().to_string();
        store.save(&t).unwrap();

        assert_eq!(store.list().total, 1);
        assert!(store.get(&t.task_id).unwrap().enabled);

        // toggle off
        let t2 = store.set_enabled(&t.task_id, false).unwrap();
        assert!(!t2.enabled);

        // complete => re-enable rejected for one-shot
        store.mark_completed_run(&t.task_id, now + 10, &TaskOutcome { success: true, message: "ok".into(), exit_code: Some(0) }).unwrap();
        let t3 = store.get(&t.task_id).unwrap();
        assert!(t3.completed);
        assert_eq!(t3.last_result.as_deref(), Some("ok"));
        assert_eq!(t3.last_exit_code, Some(0));
        assert!(store.set_enabled(&t.task_id, true).is_err());
        // ... but disabling again is fine
        assert!(!store.set_enabled(&t.task_id, false).unwrap().enabled);

        // interval tasks CAN be toggled back on even if completed
        let mut ti = sample_task("script_11223344", "interval", now);
        ti.completed = true;
        store.save(&ti).unwrap();
        assert!(store.set_enabled(&ti.task_id, true).is_ok());

        // path traversal rejected
        assert!(store.get("../api_token").is_err());

        store.delete(&t.task_id).unwrap();
        assert!(store.get(&t.task_id).is_err());
        assert!(store.delete(&t.task_id).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn due_and_wakeup_logic() {
        let now = 1_000_000u64;

        // interval: first fire = created + period (never immediate)
        let t = sample_task("script_aabbccdd", "interval", now);
        assert!(!task_is_due(&t, now));
        assert!(!task_is_due(&t, now + 60 * 60_000 - 1));
        assert!(task_is_due(&t, now + 60 * 60_000));
        assert_eq!(t.next_deadline_ms(), Some(now + 60 * 60_000));

        // timer/datetime: fire at run_at, once
        let mut t2 = sample_task("script_11223344", "timer", now);
        assert!(!task_is_due(&t2, now + 4_999));
        assert!(task_is_due(&t2, now + 5_000));
        t2.completed = true;
        assert!(!task_is_due(&t2, now + 9_999_999));
        assert_eq!(t2.next_deadline_ms(), None);

        // disabled tasks never due, no wakeups
        let mut t3 = sample_task("script_55667788", "interval", now);
        t3.enabled = false;
        assert!(!task_is_due(&t3, now + 10));
        assert_eq!(next_wakeup_ms(&[t, t2, t3], now), Some(now + 60 * 60_000));
        assert_eq!(next_wakeup_ms(&[], now), None);
    }

    #[test]
    fn interval_phase_anchored_to_creation_not_last_run() {
        let anchor = 1_700_000_000_000u64; // hora "original" de la tarea
        let mut t = sample_task("script_aabbccdd", "interval", anchor);
        t.interval_minutes = 1_440; // diaria
        let period = 24 * 60 * 60_000;

        // primer disparo = anchor + periodo (nunca inmediato)
        assert_eq!(t.interval_next_due_ms(), anchor + period);

        // ejecución TARDÍA a las anchor+periodo+5.5h (servidor reiniciado):
        // el próximo disparo sigue anclado → anchor+2*periodo, NO last+periodo
        let late = anchor + period + 5 * 3_600_000 + 30 * 60_000;
        t.last_run_ms = Some(late);
        assert_eq!(t.interval_next_due_ms(), anchor + 2 * period);
        assert!(!task_is_due(&t, anchor + 2 * period - 1));
        assert!(task_is_due(&t, anchor + 2 * period));

        // ejecución puntual (en el ancla exacta) no corre la fase
        let mut t2 = sample_task("script_11223344", "interval", anchor);
        t2.interval_minutes = 60;
        t2.last_run_ms = Some(anchor + 60 * 60_000);
        assert_eq!(t2.interval_next_due_ms(), anchor + 2 * 60 * 60_000);
    }

    #[test]
    fn missed_detection_respects_grace() {
        let now = 1_700_000_000_000u64;
        // interval: due en now+periodo; a los (periodo+4min) aún no es "perdido"
        let mut t = sample_task("script_aabbccdd", "interval", now);
        t.interval_minutes = 60;
        let due = t.interval_next_due_ms();
        assert!(!t.is_missed(due + 4 * 60_000, CATCH_UP_GRACE_MS));
        assert!(t.is_missed(due + 5 * 60_000 + 1, CATCH_UP_GRACE_MS));

        // one-shot vencido hace demasiado
        let mut t2 = sample_task("script_11223344", "timer", now);
        t2.run_at_ms = Some(now - 10 * 60_000);
        assert!(t2.is_missed(now, CATCH_UP_GRACE_MS));
        let mut t3 = sample_task("script_55667788", "timer", now);
        t3.run_at_ms = Some(now - 60_000); // vencido hace 1 min ≤ grace
        assert!(!t3.is_missed(now, CATCH_UP_GRACE_MS));

        // completada o deshabilitada nunca "perdida"
        let mut t4 = sample_task("script_99999999", "interval", now);
        t4.interval_minutes = 60;
        t4.completed = true;
        assert!(!t4.is_missed(now + 10 * 60 * 60_000, CATCH_UP_GRACE_MS));
    }

    #[test]
    fn catch_up_defaults_true_and_persists() {
        // JSON antiguo sin el campo catch_up debe cargar con default true
        let (store, dir) = tmp_store("catchup");
        let now = now_ms();
        let t = sample_task("script_aabbccdd", "interval", now);
        fs::write(
            dir.join("task_script_aabbccdd.json"),
            r#"{"task_id":"script_aabbccdd","kind":"script","schedule_mode":"interval","interval_minutes":60,"enabled":true,"completed":false,"created_at_ms":123,"config_path":"x"}"#,
        )
        .unwrap();
        let loaded = store.get("script_aabbccdd").unwrap();
        assert!(loaded.catch_up);
        assert!(t.catch_up);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn script_runner_contract_exit_code_and_message() {
        // Positive case: exit 0 + stdout message.
        let dir = crate::project_root().join("target");
        let ok = dir.join("tasks_unit_ok.py");
        let bad = dir.join("tasks_unit_bad.py");
        fs::write(&ok, "print('probe-ok-msg')\n").unwrap();
        fs::write(&bad, "import sys\nsys.stderr.write('boom-line')\nsys.exit(3)\n").unwrap();

        let mut t = sample_task("script_aabbccdd", "interval", now_ms());
        t.script = Some(ok.to_string_lossy().to_string());
        let out = run_script(&t);
        assert!(out.success, "script ok should succeed: {}", out.message);
        assert_eq!(out.message, "probe-ok-msg");
        assert_eq!(out.exit_code, Some(0));

        t.script = Some(bad.to_string_lossy().to_string());
        let out = run_script(&t);
        assert!(!out.success);
        assert_eq!(out.exit_code, Some(3));
        assert!(out.message.starts_with("exit 3:"), "unexpected message: {}", out.message);
        assert!(out.message.contains("boom-line"));

        // Missing script => graceful failure, no panic.
        t.script = Some(dir.join("tasks_unit_missing.py").to_string_lossy().to_string());
        assert!(!run_script(&t).success);

        let _ = fs::remove_file(&ok);
        let _ = fs::remove_file(&bad);
    }

    #[test]
    fn short_msg_caps_and_picks_first_line() {
        assert_eq!(short_msg("  a\n  b  ", 300), "a");
        let long = "x".repeat(500);
        assert_eq!(short_msg(&long, 300).chars().count(), 300);
        assert_eq!(short_msg("", 300), "");
    }
}
