use actix_web::{web, App, HttpServer, HttpResponse, HttpRequest, Responder};
use serde::{Deserialize, Serialize};
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::task;

extern crate heartbeat;
use heartbeat::{ActionLog, Heartbeat, ACTION_LOG_CAP};
mod events;
mod pipeline;
mod smtp;
mod tasks;

// ── API auth middleware: Host validation + shared-token check ──────
//
// Protects every /api/* route against:
//   1. DNS rebinding — requests whose Host header is not 127.0.0.1:9876
//      or localhost:9876 are rejected. A rebinding attack can control the
//      resolved IP but cannot make a browser send a forged Host header.
//   2. Unauthenticated callers — every /api/* request must carry the
//      shared secret in the `X-API-Token` header. The dashboard receives
//      the token injected into its HTML (server-side), so browser usage is
//      unchanged; direct API clients (curl, scripts) must send the header.

use actix_web::body::EitherBody;
use actix_web::dev::{Service, ServiceRequest, ServiceResponse, Transform};
use actix_web::Error as ActixError;
use std::future::{ready, Ready};
use std::rc::Rc;

/// Audit point 9: rate limit for /api/* endpoints (shared across workers).
const RATE_LIMIT_MAX_REQUESTS: u64 = 50;
const RATE_LIMIT_WINDOW_SECS: u64 = 10;

/// Audit point 9: simple fixed-window rate limiter, shared by all workers
/// via Arc. Best-effort: if the mutex is poisoned, requests are allowed.
pub struct RateLimiter {
    max_requests: u64,
    window_secs: u64,
    state: std::sync::Mutex<(u64, u64)>, // (window_start_epoch, count)
}

impl RateLimiter {
    pub fn new(max_requests: u64, window_secs: u64) -> Self {
        RateLimiter { max_requests, window_secs, state: std::sync::Mutex::new((0, 0)) }
    }

    /// Seconds left until the current fixed window resets (for `Retry-After`).
    /// Fix 2026-12-18 (audit rec): 429 responses now advertise when to retry.
    pub fn retry_after_secs(&self) -> u64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let st = match self.state.lock() {
            Ok(s) => *s,
            Err(_) => return self.window_secs,
        };
        self.window_secs.saturating_sub(now.saturating_sub(st.0)).max(1)
    }

    /// Returns true when the request is allowed, false when rate-limited.
    pub fn allow(&self) -> bool {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut st = match self.state.lock() {
            Ok(s) => s,
            Err(_) => return true,
        };
        if now.saturating_sub(st.0) >= self.window_secs {
            st.0 = now;
            st.1 = 0;
        }
        st.1 += 1;
        st.1 <= self.max_requests
    }
}

/// N2: constant-time string comparison (avoids trivial timing side channels
/// when checking the shared API token).
fn token_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Round 5 (S3): baseline security headers on EVERY response (dashboard
/// included). The dashboard is a single self-contained page with no external
/// resources, so the CSP only needs to allow its inline script/style.
fn set_sec_headers(map: &mut actix_web::http::header::HeaderMap) {
    use actix_web::http::header::{HeaderName, HeaderValue};
    const CSP: &str = "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'self'";
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("content-security-policy", CSP),
    ] {
        if let Ok(n) = HeaderName::from_bytes(name.as_bytes()) {
            if let Ok(v) = HeaderValue::from_str(value) {
                map.insert(n, v);
            }
        }
    }
}

pub struct ApiAuth {
    token: String,
    limiter: std::sync::Arc<RateLimiter>,
}

impl<S, B> Transform<S, ServiceRequest> for ApiAuth
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = ActixError> + 'static,
    B: 'static,
{
    type Response = ServiceResponse<EitherBody<B>>;
    type Error = ActixError;
    type InitError = ();
    type Transform = ApiAuthMiddleware<S>;
    type Future = Ready<Result<Self::Transform, Self::InitError>>;

    fn new_transform(&self, service: S) -> Self::Future {
        ready(Ok(ApiAuthMiddleware {
            service: Rc::new(service),
            token: Rc::new(self.token.clone()),
            limiter: self.limiter.clone(),
        }))
    }
}

pub struct ApiAuthMiddleware<S> {
    service: Rc<S>,
    token: Rc<String>,
    limiter: std::sync::Arc<RateLimiter>,
}

impl<S, B> Service<ServiceRequest> for ApiAuthMiddleware<S>
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = ActixError> + 'static,
    B: 'static,
{
    type Response = ServiceResponse<EitherBody<B>>;
    type Error = ActixError;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + 'static>,
    >;

    fn poll_ready(&self, ctx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Self::Error>> {
        self.service.poll_ready(ctx)
    }

    fn call(&self, req: ServiceRequest) -> Self::Future {
        // 1) Host header validation (DNS-rebinding protection)
        let host = req
            .headers()
            .get("host")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        if host != "127.0.0.1:9876" && host != "localhost:9876" {
            let (req, _) = req.into_parts();
            let mut res = HttpResponse::BadRequest().json(serde_json::json!({
                "success": false,
                "message": "Invalid Host header"
            }));
            set_sec_headers(res.headers_mut());
            return Box::pin(async move {
                Ok(ServiceResponse::new(req, res).map_into_right_body())
            });
        }

        // 2) Rate limiting for /api/* endpoints (audit point 9)
        if req.path().starts_with("/api/") && !self.limiter.allow() {
            let (req, _) = req.into_parts();
            let retry_after = self.limiter.retry_after_secs();
            let mut res = HttpResponse::TooManyRequests().json(serde_json::json!({
                "success": false,
                "message": "Rate limit exceeded, try again shortly"
            }));
            if let Ok(rv) = actix_web::http::header::HeaderValue::from_str(&retry_after.to_string()) {
                let _ = res.headers_mut().insert(actix_web::http::header::RETRY_AFTER, rv);
            }
            set_sec_headers(res.headers_mut());
            return Box::pin(async move {
                Ok(ServiceResponse::new(req, res).map_into_right_body())
            });
        }

        // 3) Shared-token check for /api/* endpoints only (N2: constant-time)
        if req.path().starts_with("/api/") {
            let token_ok = req
                .headers()
                .get("x-api-token")
                .and_then(|v| v.to_str().ok())
                .map(|v| token_eq(v, self.token.as_str()))
                .unwrap_or(false);
            if !token_ok {
                let (req, _) = req.into_parts();
                let mut res = HttpResponse::Unauthorized().json(serde_json::json!({
                    "success": false,
                    "message": "Missing or invalid X-API-Token header"
                }));
                set_sec_headers(res.headers_mut());
                return Box::pin(async move {
                    Ok(ServiceResponse::new(req, res).map_into_right_body())
                });
            }
        }

        let svc = self.service.clone();
        Box::pin(async move {
            let mut res = svc.call(req).await?;
            set_sec_headers(res.headers_mut());
            Ok(res.map_into_left_body())
        })
    }
}

/// Load (or create) the shared API token.
/// Priority: HEARTBEAT_API_TOKEN env var → config/api_token file →
/// generate 32 random bytes (hex) and persist them with mode 0600.
/// Audit point 10: resolve the project root at runtime.
/// Priority: HEARTBEAT_HOME env var → walk up from the current executable
/// looking for a directory containing Cargo.toml (the binary lives at
/// <root>/target/<profile>/) → current working directory.
pub fn project_root() -> std::path::PathBuf {
    if let Ok(h) = std::env::var("HEARTBEAT_HOME") {
        if !h.trim().is_empty() {
            return std::path::PathBuf::from(h.trim());
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.join("Cargo.toml").exists() {
                return anc.to_path_buf();
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
}

fn load_api_token() -> String {
    if let Ok(t) = std::env::var("HEARTBEAT_API_TOKEN") {
        if !t.trim().is_empty() {
            return t.trim().to_string();
        }
    }

    let path = project_root().join("config").join("api_token");
    if let Ok(t) = fs::read_to_string(&path) {
        let t = t.trim().to_string();
        if !t.is_empty() {
            return t;
        }
    }

    use std::io::Read;
    let mut buf = [0u8; 32];
    let mut urandom_ok = false;
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        urandom_ok = f.read_exact(&mut buf).is_ok();
    }
    if !urandom_ok {
        // Fallback only: wall-clock nanos are weak entropy. Fix 2026-12-18:
        // this mix-in used to run unconditionally, overwriting 8 of the 32
        // random bytes and cutting the token to ~216 bits of real entropy
        // even when /dev/urandom worked fine.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        buf[..8].copy_from_slice(&nanos.to_le_bytes());
    }

    let token: String = buf.iter().map(|b| format!("{:02x}", b)).collect();
    if fs::write(&path, &token).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        println!("🔑 Generated new API token, saved at {}", path.display());
    }
    token
}

/// Validate a task id coming from a URL path segment.
/// Accepts an optional known prefix ("subtitle_"/"mp3_") followed by exactly
/// an 11-char YouTube video id charset [A-Za-z0-9_-]. Rejects anything that
/// could escape the config directory via path traversal (`..`, `/`, `\0`).
fn validate_task_id(task_id: &str, prefix: &str) -> Result<String, String> {
    let clean = task_id.strip_prefix(prefix).unwrap_or(task_id);
    let ok = clean.len() == 11
        && clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(clean.to_string())
    } else {
        Err(format!("Invalid task id: '{}'", task_id))
    }
}

// ── Shell API types (existing) ───────────────────────────────────────
/// Build a 500 JSON error response (blocking task failed to join).
fn internal_task_error(_e: tokio::task::JoinError) -> HttpResponse {
    HttpResponse::InternalServerError().json(SubtitleResult {
        success: false,
        // Audit point 7: do not echo internal error details to clients.
        message: "Internal task error".to_string(),
        data: None,
    })
}

#[derive(Deserialize)]
struct ShellInput {
    command: String,
}

/// Query parameters for the schedule-toggle endpoints.
/// (`web::Query<bool>` failed to deserialize `?enabled=true` because a query
/// map must be deserialized into a named struct.)
#[derive(Deserialize)]
struct EnabledQuery {
    enabled: bool,
}

#[derive(Serialize)]
struct ShellOutput {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

// ── YouTube Subtitle API types ───────────────────────────────────────
#[derive(Deserialize)]
struct DownloadSubtitlesInput {
    url: String,
    #[serde(default = "default_lang")]
    lang: String,
    #[serde(default = "default_format")]
    format: String,
}

fn default_lang() -> String { "en".to_string() }
fn default_format() -> String { "srt".to_string() }

#[derive(Serialize)]
struct SubtitleResult {
    success: bool,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<serde_json::Value>,
}

// ── MP3 Download API types ───────────────────────────────────────────
#[derive(Deserialize)]
struct Mp3DownloadInput {
    url: String,
    #[serde(default = "default_format_mp3")]
    audio_format: String,
    #[serde(default = "default_quality_mp3")]
    quality: String,
}

fn default_format_mp3() -> String { "mp3".to_string() }
fn default_quality_mp3() -> String { "best".to_string() }

// ── yt-dlp self-update ───────────────────────────────────────────────
// yt-dlp vive dentro del venv del proyecto (.venv), por lo que
// "pip install -U yt-dlp" NO requiere sudo ni toca el python del SO.

fn venv_python() -> std::path::PathBuf {
    project_root().join(".venv").join("bin").join("python3")
}

fn ytdlp_version() -> Option<String> {
    let out = Command::new(venv_python())
        .args([
            "-c",
            "import yt_dlp; print(yt_dlp.version.__version__)",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

#[derive(Serialize)]
struct YtdlpVersionResponse {
    success: bool,
    version: Option<String>,
}

async fn ytdlp_version_ep() -> impl Responder {
    let v = task::spawn_blocking(ytdlp_version).await.unwrap_or(None);
    HttpResponse::Ok().json(YtdlpVersionResponse {
        success: v.is_some(),
        version: v,
    })
}

#[derive(Serialize)]
struct YtdlpUpdateResponse {
    success: bool,
    old_version: Option<String>,
    new_version: Option<String>,
    message: String,
    output: String,
}

async fn ytdlp_update() -> impl Responder {
    let joined = task::spawn_blocking(|| -> YtdlpUpdateResponse {
        let old = ytdlp_version();
        let out = Command::new(venv_python())
            .args([
                "-m", "pip", "install", "--upgrade", "yt-dlp",
                "--disable-pip-version-check", "--retries", "2", "--timeout", "60",
            ])
            .output();
        let (ok, text) = match out {
            Ok(o) => {
                let mut buf = o.stdout.clone();
                buf.extend_from_slice(&o.stderr);
                (o.status.success(), String::from_utf8_lossy(&buf).to_string())
            }
            Err(e) => (false, format!("Error al lanzar pip: {}", e)),
        };
        let new = ytdlp_version();
        // Conserva solo las últimas ~2000 chars del log de pip
        let chars: Vec<char> = text.chars().collect();
        let start = chars.len().saturating_sub(2000);
        let output: String = chars[start..].iter().collect();
        let message = if ok {
            match (&old, &new) {
                (Some(o), Some(n)) if o == n => {
                    format!("yt-dlp ya está en la última versión ({n}).")
                }
                (Some(o), Some(n)) => format!("yt-dlp actualizado: {o} → {n}"),
                (_, Some(n)) => format!("yt-dlp actualizado a {n}"),
                _ => "Actualización completada (versión no detectada)".to_string(),
            }
        } else {
            "Falló la actualización de yt-dlp (mira el log)".to_string()
        };
        YtdlpUpdateResponse { success: ok, old_version: old, new_version: new, message, output }
    })
    .await;
    match joined {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => HttpResponse::InternalServerError().body(format!("task error: {e}")),
    }
}

// ── YouTube cookies (Netscape cookies.txt, opcional) ─────────────────
// Pasan a yt-dlp vía 'cookiefile' en todos los scripts del pipeline.
// Usar las cookies de una sesión logueada ayuda a YouTube a no tratar el
// tráfico como anónimo: menos HTTP 429 y menos bot-checks. Se suben desde
// el dashboard o copiando el fichero a config/cookies.txt (o vía
// $HEARTBEAT_YTDLP_COOKIEFILE).

fn cookies_path() -> std::path::PathBuf {
    project_root().join("config").join("cookies.txt")
}

/// Cuenta cookies Netscape (líneas con ≥7 campos separados por tab) y
/// devuelve sus dominios únicos, preservando el orden de aparición.
fn parse_netscape_cookies(text: &str) -> (usize, Vec<String>) {
    let mut n = 0usize;
    let mut domains: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() >= 7 {
            n += 1;
            // Columna 0 = dominio (1 = includeSubdomains, 2 = path, …)
            let d = f[0].to_string();
            if !domains.contains(&d) {
                domains.push(d);
            }
        }
    }
    (n, domains)
}

#[derive(Serialize)]
struct CookiesStatus {
    exists: bool,
    cookie_count: usize,
    domains: Vec<String>,
    size_bytes: u64,
    modified_epoch: Option<u64>,
}

async fn cookies_get() -> impl Responder {
    let status = task::spawn_blocking(|| -> CookiesStatus {
        let path = cookies_path();
        match fs::read_to_string(&path) {
            Ok(text) => {
                let (n, domains) = parse_netscape_cookies(&text);
                let modified_epoch = fs::metadata(&path).ok().and_then(|m| {
                    m.modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                });
                CookiesStatus {
                    exists: true,
                    cookie_count: n,
                    domains,
                    size_bytes: text.len() as u64,
                    modified_epoch,
                }
            }
            Err(_) => CookiesStatus {
                exists: false,
                cookie_count: 0,
                domains: vec![],
                size_bytes: 0,
                modified_epoch: None,
            },
        }
    })
    .await
    .unwrap_or(CookiesStatus {
        exists: false,
        cookie_count: 0,
        domains: vec![],
        size_bytes: 0,
        modified_epoch: None,
    });
    HttpResponse::Ok().json(status)
}

async fn cookies_put(body: String) -> impl Responder {
    let (n, domains) = parse_netscape_cookies(&body);
    if n == 0 {
        return HttpResponse::BadRequest().json(serde_json::json!({
            "success": false,
            "message": "El fichero no parece un cookies.txt Netscape válido (0 cookies con 7 campos por línea). Exporta desde el navegador con una extensión tipo 'Get cookies.txt LOCALLY'."
        }));
    }
    // Deben haber cookies de YouTube o no servirán para nada: rechazar
    // para no sobrescribir unas buenas con un export equivocado.
    let has_yt = domains.iter().any(|d| d.contains("youtu"));
    if !has_yt {
        return HttpResponse::BadRequest().json(serde_json::json!({
            "success": false,
            "message": format!("El cookies.txt no contiene cookies de YouTube (dominios: {}). Exporta estando logueado en youtube.com.", domains.join(", "))
        }));
    }
    let path = cookies_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    // Escritura atómica (tmp + rename): un crash a mitad no deja cookies corruptas.
    let tmp = path.with_file_name("cookies.txt.tmp");
    match fs::write(&tmp, &body).and_then(|_| fs::rename(&tmp, &path)) {
        Ok(_) => {
            use std::os::unix::fs::PermissionsExt;
            // Contienen secretos de sesión: solo el usuario puede leerlas.
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
            eprintln!("[cookies] guardadas {n} cookies en {:?}", path);
            HttpResponse::Ok().json(serde_json::json!({
                "success": true,
                "cookie_count": n,
                "domains": domains,
                "message": format!("Cookies guardadas: {} ({})", n, domains.join(", "))
            }))
        }
        Err(e) => HttpResponse::InternalServerError().json(serde_json::json!({
            "success": false,
            "message": format!("Error escribiendo cookies.txt: {e}")
        })),
    }
}

async fn cookies_delete() -> impl Responder {
    match fs::remove_file(cookies_path()) {
        Ok(_) => {
            eprintln!("[cookies] fichero eliminado");
            HttpResponse::Ok().json(serde_json::json!({"success": true, "message": "Cookies eliminadas"}))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            HttpResponse::Ok().json(serde_json::json!({"success": true, "message": "No había cookies que eliminar"}))
        }
        Err(e) => HttpResponse::InternalServerError().json(serde_json::json!({
            "success": false,
            "message": format!("Error: {e}")
        })),
    }
}

/// Current unix time in seconds (audit point 6).
fn now_epoch_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ── Input validation (audit point 5) ─────────────────────────────────
/// Audio codecs/formats accepted by the MP3 pipeline (whitelist).
const ALLOWED_AUDIO_FORMATS: [&str; 9] = ["mp3", "m4a", "aac", "opus", "flac", "wav", "webm", "mkv", "ogg"];

/// Validate an audio format against the whitelist (case-insensitive).
fn validate_audio_format(f: &str) -> Result<String, String> {
    let f = f.trim().to_ascii_lowercase();
    if ALLOWED_AUDIO_FORMATS.contains(&f.as_str()) {
        Ok(f)
    } else {
        Err(format!(
            "Invalid audio_format '{}': allowed are {}",
            f,
            ALLOWED_AUDIO_FORMATS.join(", ")
        ))
    }
}

/// Validate the quality option: either "best" or 1-4 ASCII digits.
fn validate_quality(q: &str) -> Result<String, String> {
    // Accept 'best', a bare bitrate ('128') and UI-style '128kbps'/'128kb':
    // suffixes are stripped so yt-dlp always receives a plain number.
    let q0 = q.trim();
    let q = q0.trim_end_matches("kbps").trim_end_matches("kb").trim();
    if q == "best" || (!q.is_empty() && q.len() <= 4 && q.chars().all(|c| c.is_ascii_digit())) {
        Ok(q.to_string())
    } else {
        Err("Invalid quality: must be 'best' or 1-4 digits".to_string())
    }
}

/// Restrict URLs to YouTube (http/https + known hosts) or a bare 11-char
/// video id. Everything else is rejected before reaching yt-dlp (point 5).
fn validate_youtube_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    if url.len() == 11 && url.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Ok(url.to_string());
    }
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .ok_or_else(|| "URL must start with http:// or https://".to_string())?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    const ALLOWED_HOSTS: [&str; 6] = [
        "youtube.com", "www.youtube.com", "m.youtube.com",
        "music.youtube.com", "youtu.be", "www.youtu.be",
    ];
    if ALLOWED_HOSTS.contains(&host) {
        Ok(url.to_string())
    } else {
        let shown: String = host.chars().filter(|c| c.is_alphanumeric() || *c == '.' || *c == '-').take(50).collect();
        Err(format!("URL host not allowed: only youtube.com and youtu.be (got '{}')", shown))
    }
}


// ── Shell API handler (unchanged) ────────────────────────────────────
/// Audit point 8 + round 5 (S2): append one JSON line per shell invocation
/// to logs/shell_audit.log (file created 0600). `source` distinguishes the
/// ad-hoc /api/shell/execute endpoint ("api") from scheduled/manual task
/// runs ("task:<id>"). Best-effort: logging problems never fail the request.
pub fn audit_shell(command: &str, exit_code: i32, source: &str) {
    use std::io::Write;
    let path = project_root().join("logs").join("shell_audit.log").to_string_lossy().to_string();
    let created = !std::path::Path::new(path.as_str()).exists();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        if created {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let line = serde_json::json!({ "ts": ts, "exit": exit_code, "src": source, "cmd": command });
        let _ = writeln!(f, "{}", line);
    }
}

async fn shell_execute(input: web::Json<ShellInput>) -> impl Responder {
    let cmd = input.command.clone();

    let result = task::spawn_blocking(move || {
        match Command::new("sh").arg("-c").arg(&cmd).output() {
            Ok(output) => {
                let out = ShellOutput {
                    stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                    stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                    exit_code: output.status.code().unwrap_or(-1),
                };
                audit_shell(&cmd, out.exit_code, "api");
                out
            }
            Err(e) => {
                audit_shell(&cmd, -1, "api");
                ShellOutput {
                    stdout: String::new(),
                    stderr: format!("Command execution failed: {}", e),
                    exit_code: -1,
                }
            }
        }
    })
    .await;

    match result {
        Ok(output) => HttpResponse::Ok().json(output),
        Err(e) => HttpResponse::InternalServerError().json(ShellOutput {
            stdout: String::new(),
            stderr: format!("Task error: {}", e),
            exit_code: -1,
        }),
    }
}

// ── Subtitle API handlers ────────────────────────────────────────────

// ── YouTube search (two-step download UI: search first, pick, then download) ──

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
}

async fn search_youtube(query: web::Query<SearchQuery>) -> impl Responder {
    let q = query.into_inner().q;
    let q = q.trim().to_string();
    if q.is_empty() {
        return HttpResponse::BadRequest().json(serde_json::json!({
            "status": "error", "message": "Missing query parameter 'q'"
        }));
    }
    if q.chars().count() > 200 {
        return HttpResponse::BadRequest().json(serde_json::json!({
            "status": "error", "message": "Query too long (max 200 chars)"
        }));
    }

    // yt-dlp runs a blocking subprocess: keep async workers free.
    let result = task::spawn_blocking(move || {
        let mgr = pipeline::YoutubePipelineManager::new();
        mgr.youtube_search(&q, 15)
    })
    .await;

    match result {
        Ok(Ok(items)) => HttpResponse::Ok().json(serde_json::json!({
            "status": "success", "count": items.len(), "results": items
        })),
        Ok(Err(e)) => HttpResponse::InternalServerError().json(serde_json::json!({
            "status": "error", "message": format!("Search failed: {}", e)
        })),
        Err(e) => internal_task_error(e),
    }
}

async fn download_subtitles(input: web::Json<DownloadSubtitlesInput>) -> impl Responder {
    let input = input.into_inner();

    // Audit point 5: restrict URLs to YouTube before any pipeline call.
    if let Err(msg) = validate_youtube_url(&input.url) {
        return HttpResponse::BadRequest().json(SubtitleResult {
            success: false, message: msg, data: None,
        });
    }

    // The pipeline spawns blocking Python/yt-dlp subprocesses: run them on a
    // dedicated blocking thread so async workers are never stalled.
    let result = task::spawn_blocking(move || -> SubtitleResult {
        let mgr = pipeline::YoutubePipelineManager::new();

        let info_result = mgr.list_subtitles(&input.url);
        if !info_result.success || info_result.title.is_none() {
            return SubtitleResult {
                success: false,
                message: "Could not fetch video info. The URL may be invalid or the video may not exist.".to_string(),
                data: None,
            };
        }

        let video_title = info_result.title.clone().unwrap_or_default();

        let dl_result = mgr.download_subtitles(&input.url, &input.lang, &input.format);
        if dl_result.success {
            SubtitleResult {
                success: true,
                message: format!(
                    "Downloaded subtitles for \"{}\" ([{}], {} KB)",
                    video_title, dl_result.language, dl_result.size_kb.unwrap_or(0.0) as i64
                ),
                data: serde_json::to_value(&dl_result).ok(),
            }
        } else {
            SubtitleResult {
                success: false,
                message: dl_result.error.unwrap_or_else(|| "Unknown error".to_string()),
                data: None,
            }
        }
    }).await;

    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

async fn list_subtitles(input: web::Query<DownloadSubtitlesInput>) -> impl Responder {
    let query = input.into_inner();

    // Audit point 5: restrict URLs to YouTube before any pipeline call.
    if let Err(msg) = validate_youtube_url(&query.url) {
        return HttpResponse::BadRequest().json(SubtitleResult {
            success: false, message: msg, data: None,
        });
    }
    let result = task::spawn_blocking(move || -> SubtitleResult {
        let mgr = pipeline::YoutubePipelineManager::new();
        let info = mgr.list_subtitles(&query.url);

        if !info.success {
            return SubtitleResult {
                success: false,
                message: "Could not list subtitles.".to_string(),
                data: None,
            };
        }

        SubtitleResult {
            success: true,
            message: format!("Available subtitles for \"{}\"", info.title.as_deref().unwrap_or("Unknown Video")),
            data: serde_json::to_value(&info).ok(),
        }
    }).await;

    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

async fn schedule_download(input: web::Json<DownloadSubtitlesInput>) -> impl Responder {
    let input = input.into_inner();

    // Audit point 5: restrict URLs to YouTube before any pipeline call.
    if let Err(msg) = validate_youtube_url(&input.url) {
        return HttpResponse::BadRequest().json(SubtitleResult {
            success: false, message: msg, data: None,
        });
    }

    let result = task::spawn_blocking(move || -> SubtitleResult {
        let mgr = pipeline::YoutubePipelineManager::new();

        // Validate the URL first
        let info_result = mgr.list_subtitles(&input.url);
        if !info_result.success || info_result.title.is_none() {
            return SubtitleResult {
                success: false,
                message: "Invalid or inaccessible video URL.".to_string(),
                data: None,
            };
        }

        // Create a schedule with default 60-minute interval
        let sched = mgr.create_schedule(&input.url, &input.lang, 60);
        match sched {
            Ok(t) => SubtitleResult {
                success: true,
                message: format!("Scheduled subtitle download for \"{}\" every 60 minutes", t.video_url),
                data: serde_json::to_value(&t).ok(),
            },
            Err(err) => SubtitleResult {
                success: false,
                message: err,
                data: None,
            },
        }
    }).await;

    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

async fn list_schedules() -> impl Responder {
    let result = task::spawn_blocking(|| -> SubtitleResult {
        let mgr = pipeline::YoutubePipelineManager::new();
        let task_list = mgr.list_schedules();

        SubtitleResult {
            success: true,
            message: format!("{} scheduled task(s)", task_list.total),
            data: serde_json::to_value(&task_list).ok(),
        }
    }).await;

    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

async fn toggle_schedule(task_id: web::Path<String>, enabled: web::Query<EnabledQuery>) -> impl Responder {
    let task_id = task_id.into_inner();
    let enabled_val = enabled.into_inner().enabled;

    // Path-traversal guard: validate before touching the filesystem.
    if let Err(msg) = validate_task_id(&task_id, "subtitle_") {
        return HttpResponse::BadRequest().json(SubtitleResult {
            success: false,
            message: msg,
            data: None,
        });
    }

    let result = task::spawn_blocking(move || -> SubtitleResult {
        let mgr = pipeline::YoutubePipelineManager::new();
        match mgr.toggle_task(&task_id, enabled_val) {
            Ok(t) => SubtitleResult {
                success: true,
                message: format!("Task {} to {}", task_id, if enabled_val { "enabled" } else { "disabled" }),
                data: serde_json::to_value(&t).ok(),
            },
            Err(err) => SubtitleResult {
                success: false,
                message: err,
                data: None,
            },
        }
    }).await;

    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

async fn execute_schedule(task_id: web::Path<String>) -> impl Responder {
    let task_id = task_id.into_inner();

    // Path-traversal guard: validate before building filesystem paths.
    let clean_id = match validate_task_id(&task_id, "subtitle_") {
        Ok(id) => id,
        Err(msg) => {
            return HttpResponse::BadRequest().json(SubtitleResult {
                success: false,
                message: msg,
                data: None,
            });
        }
    };

    let result = task::spawn_blocking(move || -> SubtitleResult {
        let mgr = pipeline::YoutubePipelineManager::new();

        // Read the config file to get the actual video URL
        let config_path = format!("{}/config/schedule_{}.json", project_root().display(), clean_id);

        let content = match fs::read_to_string(&config_path) {
            Ok(c) => c,
            Err(_) => {
                return SubtitleResult {
                    success: false,
                    message: "Task config not found".to_string(),
                    data: None,
                };
            }
        };

        let sched_task: pipeline::ScheduleTask = match serde_json::from_str(&content) {
            Ok(t) => t,
            Err(_) => {
                return SubtitleResult {
                    success: false,
                    message: "Invalid task config".to_string(),
                    data: None,
                };
            }
        };

        // Validate the video URL before executing
        let info_result = mgr.list_subtitles(&sched_task.video_url);
        if !info_result.success || info_result.title.is_none() {
            return SubtitleResult {
                success: false,
                message: format!("Could not access video for task '{}'", task_id),
                data: None,
            };
        }

        let dl_result = mgr.execute_task(&task_id);
        match dl_result {
            Ok(result) => SubtitleResult {
                success: true,
                message: "Execution complete".to_string(),
                data: serde_json::to_value(&result).ok(),
            },
            Err(err) => SubtitleResult {
                success: false,
                message: err,
                data: None,
            },
        }
    }).await;

    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

async fn download_mp3(input: web::Json<Mp3DownloadInput>) -> impl Responder {
    let input = input.into_inner();

    // Audit point 5: whitelist formats, validate quality and restrict URLs.
    if let Err(msg) = validate_youtube_url(&input.url) {
        return HttpResponse::BadRequest().json(SubtitleResult {
            success: false, message: msg, data: None,
        });
    }
    if let Err(msg) = validate_audio_format(&input.audio_format) {
        return HttpResponse::BadRequest().json(SubtitleResult {
            success: false, message: msg, data: None,
        });
    }
    let quality = match validate_quality(&input.quality) {
        Ok(q) => q,
        Err(msg) => {
            return HttpResponse::BadRequest().json(SubtitleResult {
                success: false, message: msg, data: None,
            })
        }
    };

    // The pipeline spawns blocking Python/yt-dlp subprocesses: run them on a
    // dedicated blocking thread so async workers are never stalled.
    let result = task::spawn_blocking(move || -> SubtitleResult {
        let mgr = pipeline::YoutubePipelineManager::new();

        // Validate the URL first
        let info_result = mgr.list_mp3_info(&input.url);
        if !info_result.success || info_result.title.is_none() {
            // Propagate the pipeline's real error (e.g. missing yt-dlp,
            // unsupported URL) instead of hiding it behind a generic message.
            return SubtitleResult {
                success: false,
                message: match info_result.error {
                    Some(e) => format!("Could not fetch video info: {}", e),
                    None => "Could not fetch video info. The URL may be invalid or the video may not exist.".to_string(),
                },
                data: None,
            };
        }

        let video_title = info_result.title.clone().unwrap_or_default();

        // Download MP3
        let dl_result = mgr.download_mp3(&input.url, &input.audio_format, &quality);

        if dl_result.success {
            SubtitleResult {
                success: true,
                message: format!(
                    "Downloaded MP3 for \"{}\" ({:.2} MB, quality: {})",
                    video_title, dl_result.file_size_mb.unwrap_or(0.0), dl_result.quality
                ),
                data: serde_json::to_value(&dl_result).ok(),
            }
        } else {
            SubtitleResult {
                success: false,
                message: dl_result.error.unwrap_or_else(|| "Unknown error".to_string()),
                data: None,
            }
        }
    }).await;

    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

async fn list_mp3_schedules() -> impl Responder {
    let result = task::spawn_blocking(|| -> SubtitleResult {
        let mgr = pipeline::YoutubePipelineManager::new();
        let task_list = mgr.list_mp3_schedules();

        SubtitleResult {
            success: true,
            message: format!("{} MP3 schedule(s)", task_list.total),
            data: serde_json::to_value(&task_list).ok(),
        }
    }).await;

    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

async fn schedule_mp3_download(input: web::Json<Mp3DownloadInput>) -> impl Responder {
    let input = input.into_inner();

    // Audit point 5: whitelist formats, validate quality and restrict URLs.
    if let Err(msg) = validate_youtube_url(&input.url) {
        return HttpResponse::BadRequest().json(SubtitleResult {
            success: false, message: msg, data: None,
        });
    }
    if let Err(msg) = validate_audio_format(&input.audio_format) {
        return HttpResponse::BadRequest().json(SubtitleResult {
            success: false, message: msg, data: None,
        });
    }
    let quality = match validate_quality(&input.quality) {
        Ok(q) => q,
        Err(msg) => {
            return HttpResponse::BadRequest().json(SubtitleResult {
                success: false, message: msg, data: None,
            })
        }
    };

    // Pipeline/yt-dlp calls are blocking: run on a dedicated blocking thread.
    let result = task::spawn_blocking(move || -> SubtitleResult {
        let mgr = pipeline::YoutubePipelineManager::new();

        // Validate the URL first
        let info_result = mgr.list_mp3_info(&input.url);
        if !info_result.success || info_result.title.is_none() {
            return SubtitleResult {
                success: false,
                message: "Invalid or inaccessible video URL.".to_string(),
                data: None,
            };
        }

        // Create a schedule with default 60-minute interval
        let task = mgr.create_mp3_schedule(&input.url, &input.audio_format, &quality, 60);
        match task {
            Ok(t) => SubtitleResult {
                success: true,
                message: format!("Scheduled MP3 download for \"{}\" every 60 minutes", t.video_url),
                data: serde_json::to_value(&t).ok(),
            },
            Err(e) => SubtitleResult {
                success: false,
                message: e,
                data: None,
            },
        }
    }).await;

    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

async fn toggle_mp3_schedule(task_id: web::Path<String>, enabled: web::Query<EnabledQuery>) -> impl Responder {
    let task_id = task_id.into_inner();
    let enabled_val = enabled.into_inner().enabled;

    // Path-traversal guard: validate before touching the filesystem.
    if let Err(msg) = validate_task_id(&task_id, "mp3_") {
        return HttpResponse::BadRequest().json(SubtitleResult {
            success: false,
            message: msg,
            data: None,
        });
    }

    let result = task::spawn_blocking(move || -> SubtitleResult {
        let mgr = pipeline::YoutubePipelineManager::new();
        match mgr.toggle_mp3_task(&task_id, enabled_val) {
            Ok(t) => SubtitleResult {
                success: true,
                message: format!("MP3 task {} to {}", task_id, if enabled_val { "enabled" } else { "disabled" }),
                data: serde_json::to_value(&t).ok(),
            },
            Err(e) => SubtitleResult {
                success: false,
                message: e,
                data: None,
            },
        }
    }).await;

    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

async fn execute_mp3_schedule(task_id: web::Path<String>) -> impl Responder {
    let task_id = task_id.into_inner();

    // Path-traversal guard: validate before building filesystem paths.
    let clean_id = match validate_task_id(&task_id, "mp3_") {
        Ok(id) => id,
        Err(msg) => {
            return HttpResponse::BadRequest().json(SubtitleResult {
                success: false,
                message: msg,
                data: None,
            });
        }
    };

    // Config reads + pipeline calls (Python/yt-dlp subprocesses) are blocking:
    // run them on a dedicated blocking thread.
    let result = task::spawn_blocking(move || -> SubtitleResult {
        let mgr = pipeline::YoutubePipelineManager::new();

        // Read the config file to get the actual video URL
        let config_path = format!("{}/config/mp3_schedule_{}.json", project_root().display(), clean_id);

        let content = match fs::read_to_string(&config_path) {
            Ok(c) => c,
            Err(_) => {
                return SubtitleResult {
                    success: false,
                    message: "MP3 task config not found".to_string(),
                    data: None,
                };
            }
        };

        let task: pipeline::Mp3ScheduleTask = match serde_json::from_str(&content) {
            Ok(t) => t,
            Err(_) => {
                return SubtitleResult {
                    success: false,
                    message: "Invalid MP3 task config".to_string(),
                    data: None,
                };
            }
        };

        // Validate the video URL before executing
        let info_result = mgr.list_mp3_info(&task.video_url);
        if !info_result.success || info_result.title.is_none() {
            return SubtitleResult {
                success: false,
                message: format!("Could not access video for MP3 task '{}'", task_id),
                data: None,
            };
        }

        let dl_result = mgr.execute_mp3_task(&task_id);
        match dl_result {
            Ok(dl) => SubtitleResult {
                success: true,
                message: "MP3 execution complete".to_string(),
                data: serde_json::to_value(&dl).ok(),
            },
            Err(e) => SubtitleResult {
                success: false,
                message: e,
                data: None,
            },
        }
    }).await;

    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

// ── Dashboard (unchanged) ────────────────────────────────────────────
// The dashboard HTML is served with the API token injected into the
// __API_TOKEN__ placeholder, so its fetch() calls are authenticated
// without any browser-side configuration.
async fn dashboard(req: HttpRequest, api_token: web::Data<String>) -> impl Responder {
    // The dashboard HTML is embedded at compile time so the binary is
    // fully self-contained for distributed releases (no src/ needed).
    let content = include_str!("dashboard.html");
    // Round 5 (S1): the token is only embedded when the request
    // already presents a valid X-API-Token. Anonymous GETs (any
    // local process or other-user page on loopback) receive the
    // page in "prompt" mode and learn nothing secret.
    let presented = req
        .headers()
        .get("x-api-token")
        .and_then(|v| v.to_str().ok())
        .map(|v| token_eq(v, api_token.as_str()))
        .unwrap_or(false);
    let injected = if presented { api_token.as_str() } else { "" };
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(content.replace("__API_TOKEN__", injected))
}

// ── Generic pipeline task API (refactor 2026-12-15) ──────────────
//
// New dashboard tab "Tareas": one form that schedules ANY task kind
// (today: YouTube subtitles/MP3 via the yt-dlp pipeline; future: console
// .py scripts returning an exit code + a short result message — the
// runner contract lives in src/tasks.rs) under three scheduling modes:
//   * interval — cyclic (UI presets: hourly / daily / weekly / custom)
//   * timer    — one-shot, delay in ms/s/min/hr/days (100 ms .. 10 y)
//   * datetime — one-shot at an absolute date+time
// Independent from the legacy schedule_<id>.json endpoints above, which
// keep serving the Downloads tab. Task ids are payload-derived, so
// re-creating the same task updates it in place.

/// Waker poked by the task API so the deadline-driven scheduler loop
/// re-checks immediately after a task is created/toggled/deleted
/// (instead of waiting for its next sleep — capped at 5 s).
pub struct TimerWaker(pub std::sync::Arc<tokio::sync::Notify>);

#[derive(Deserialize)]
struct TaskScheduleInput {
    mode: String,
    #[serde(default)]
    interval_minutes: Option<u64>,
    #[serde(default)]
    delay_ms: Option<u64>,
    #[serde(default)]
    run_at_ms: Option<u64>,
    /// Catch-up (2026-12-15): true (default) = un slot vencido durante una
    /// detención del servidor se ejecuta al reanudar; false = se consume el
    /// ciclo sin ejecutar (queda registrado en el action log e historial).
    #[serde(default)]
    catch_up: Option<bool>,
    /// Hora fija "HH:MM" para cíclicas (la UI la envía con first_due_ms).
    #[serde(default)]
    at: Option<String>,
    /// Epoch-ms del primer disparo deseado (la UI lo calcula desde `at` en
    /// la tz del navegador); desplaza el ancla para fijar la fase.
    #[serde(default)]
    first_due_ms: Option<u64>,
}

#[derive(Deserialize)]
struct CreateTaskInput {
    kind: String,
    #[serde(default)]
    url: Option<String>,
    /// Named inputs for script tasks → passed to the script as `--name value`.
    #[serde(default)]
    params: Option<Vec<TaskParamInput>>,
    /// Terminal command for `command` tasks (run via `sh -c`).
    #[serde(default)]
    command: Option<String>,
    /// Optional email result notification: stored SMTP credential + recipient.
    #[serde(default)]
    notify_config_id: Option<String>,
    #[serde(default)]
    notify_to: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    audio_format: Option<String>,
    #[serde(default)]
    quality: Option<String>,
    #[serde(default)]
    script: Option<String>,
    #[serde(default)]
    args: Option<Vec<String>>,
    schedule: TaskScheduleInput,
}

#[derive(Deserialize)]
struct ToggleTaskQuery {
    enabled: bool,
}

fn task_bad_request(msg: String) -> HttpResponse {
    HttpResponse::BadRequest().json(SubtitleResult { success: false, message: msg, data: None })
}

/// Human-readable schedule description for API messages (the dashboard
/// renders its own prettier version from the task JSON).
fn schedule_label(mode: &str, interval_minutes: u64, delay_ms: Option<u64>, run_at_ms: Option<u64>, at: Option<&str>) -> String {
    match mode {
        "interval" => {
            let m = interval_minutes;
            let base = if m.is_multiple_of(10_080) { format!("cada {} semana(s)", m / 10_080) }
            else if m.is_multiple_of(1_440) { format!("cada {} día(s)", m / 1_440) }
            else if m.is_multiple_of(60) { format!("cada {} hora(s)", m / 60) }
            else { format!("cada {} minuto(s)", m) };
            match at {
                Some(a) => format!("{} a las {}", base, a),
                None => base,
            }
        }
        "timer" => format!("una vez en {} ms", delay_ms.unwrap_or(0)),
        _ => format!("una vez el epoch-ms {}", run_at_ms.unwrap_or(0)),
    }
}

async fn create_task(input: web::Json<CreateTaskInput>, waker: web::Data<TimerWaker>, store: SmtpStoreData) -> impl Responder {
    let input = input.into_inner();
    let kind = input.kind.trim().to_string();
    if !tasks::TASK_KINDS.contains(&kind.as_str()) {
        return task_bad_request(format!("kind inválido: '{}' (aceptados: {})", kind, tasks::TASK_KINDS.join(", ")));
    }

    let mut spec = tasks::TaskSpec { kind: kind.clone(), ..Default::default() };

    // Per-kind semantic validation reusing the existing yt-dlp validators
    // (audit point 5) so the generic endpoint gets the same hardening.
    if kind.starts_with("youtube_") {
        let raw_url = input.url.as_deref().unwrap_or("").trim();
        if raw_url.is_empty() {
            return task_bad_request("url es obligatoria para tareas de YouTube".to_string());
        }
        match validate_youtube_url(raw_url) {
            Ok(u) => spec.url = Some(u),
            Err(m) => return task_bad_request(m),
        }
        if kind == "youtube_subtitle" {
            let lang = input.lang.as_deref().unwrap_or("es").trim().to_string();
            if lang.is_empty() || lang.chars().count() > 10 || lang.chars().any(|c| c.is_control()) {
                return task_bad_request("lang inválido (1-10 caracteres)".to_string());
            }
            let fmt = input.format.as_deref().unwrap_or("srt").trim().to_ascii_lowercase();
            if fmt != "srt" && fmt != "vtt" {
                return task_bad_request("formato de subtítulo inválido: usa 'srt' o 'vtt'".to_string());
            }
            spec.lang = lang;
            spec.format = fmt;
        } else {
            match validate_audio_format(input.audio_format.as_deref().unwrap_or("mp3")) {
                Ok(f) => spec.audio_format = f,
                Err(m) => return task_bad_request(m),
            }
            match validate_quality(input.quality.as_deref().unwrap_or("best")) {
                Ok(q) => spec.quality = q,
                Err(m) => return task_bad_request(m),
            }
        }
    } else if kind == "command" {
        spec.command = input.command.as_deref().map(|s| s.trim().to_string());
    } else {
        // script kind: path/args structural checks happen in build_task
        spec.script = input.script.as_deref().map(|s| s.trim().to_string());
        spec.args = input.args.unwrap_or_default();
        if let Some(ps) = input.params {
            for p in ps {
                spec.params.push(tasks::TaskParam { name: p.name, value: p.value });
            }
        }
    }

    // Email notification: the credential MUST be one already saved in the
    // system (the UI offers a dropdown of /api/smtp/configs); reject unknown
    // ids here so the error surfaces when creating the task, not later.
    if let Some(cid) = input.notify_config_id.as_deref().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let known = smtp_lock(&store).find(cid).is_some();
        if !known {
            return task_bad_request(format!("notify_config_id '{}': no es una credencial SMTP guardada (créala en la pestaña Email)", cid));
        }
        spec.notify_config_id = Some(cid.to_string());
        spec.notify_to = input.notify_to.as_deref().map(|s| s.trim().to_string());
    } else if input.notify_to.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
        return task_bad_request("notify_to requiere notify_config_id (elige una credencial guardada)".to_string());
    }

    spec.schedule_mode = input.schedule.mode.trim().to_string();
    spec.interval_minutes = input.schedule.interval_minutes.unwrap_or(0);
    spec.delay_ms = input.schedule.delay_ms;
    spec.run_at_ms = input.schedule.run_at_ms;
    spec.catch_up = input.schedule.catch_up;
    spec.at = input.schedule.at;
    spec.first_due_ms = input.schedule.first_due_ms;

    // Static validation (build_task) runs in the request body so input
    // errors answer 400 — same convention as the legacy endpoints; only the
    // runtime check below (yt-dlp reachability) keeps the 200+success:false
    // pattern.
    let config_dir = project_root().join("config");
    let now = tasks::now_ms();
    let t = match tasks::build_task(&spec, now, &config_dir) {
        Ok(t) => t,
        Err(m) => return task_bad_request(m),
    };
    let existed = std::path::Path::new(&t.config_path).exists();

    let w = waker.0.clone();
    let result = task::spawn_blocking(move || -> SubtitleResult {
        // YouTube kinds: verify the URL is accessible before scheduling
        // (same check the legacy schedule endpoints do — blocking yt-dlp call).
        if t.kind.starts_with("youtube_") {
            let mgr = pipeline::YoutubePipelineManager::new();
            let ok = if t.kind == "youtube_subtitle" {
                let info = mgr.list_subtitles(t.url.as_deref().unwrap_or(""));
                info.success && info.title.is_some()
            } else {
                mgr.list_mp3_info(t.url.as_deref().unwrap_or("")).success
            };
            if !ok {
                return SubtitleResult {
                    success: false,
                    message: "Invalid or inaccessible video URL.".to_string(),
                    data: None,
                };
            }
        }

        let label = schedule_label(&t.schedule_mode, t.interval_minutes, spec.delay_ms, t.run_at_ms, t.at.as_deref());
        if let Err(e) = tasks::TaskStore::new().save(&t) {
            return SubtitleResult { success: false, message: e, data: None };
        }
        SubtitleResult {
            success: true,
            message: format!("{} {} — {}", if existed { "Tarea actualizada" } else { "Tarea programada" }, t.task_id, label),
            data: serde_json::to_value(&t).ok(),
        }
    }).await;

    match result {
        Ok(res) => {
            if res.success {
                w.notify_waiters();
            }
            HttpResponse::Ok().json(res)
        }
        Err(e) => internal_task_error(e),
    }
}

async fn list_tasks() -> impl Responder {
    let result = task::spawn_blocking(|| -> SubtitleResult {
        let view = tasks::TaskStore::new().list();
        SubtitleResult {
            success: true,
            message: format!("{} task(s)", view.total),
            data: serde_json::to_value(&view).ok(),
        }
    }).await;
    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

async fn toggle_task(task_id: web::Path<String>, q: web::Query<ToggleTaskQuery>, waker: web::Data<TimerWaker>) -> impl Responder {
    let id = task_id.into_inner();
    let enabled = q.enabled;
    let w = waker.0.clone();
    let result = task::spawn_blocking(move || -> SubtitleResult {
        let store = tasks::TaskStore::new();
        match store.set_enabled(&id, enabled) {
            Ok(t) => SubtitleResult {
                success: true,
                message: format!("Tarea {} {}", t.task_id, if enabled { "habilitada" } else { "deshabilitada" }),
                data: serde_json::to_value(&t).ok(),
            },
            Err(m) => SubtitleResult { success: false, message: m, data: None },
        }
    }).await;
    match result {
        Ok(res) => {
            if res.success {
                w.notify_waiters();
            }
            HttpResponse::Ok().json(res)
        }
        Err(e) => internal_task_error(e),
    }
}

async fn run_task_now(task_id: web::Path<String>, action_log: web::Data<ActionLogShared>, smtp_store: SmtpStoreData) -> impl Responder {
    let id = task_id.into_inner();
    let log = action_log.into_inner();
    let smtp = smtp_store.clone();
    let result = task::spawn_blocking(move || -> SubtitleResult {
        let store = tasks::TaskStore::new();
        let mgr = pipeline::YoutubePipelineManager::new();
        let t = match store.get(&id) {
            Ok(t) => t,
            Err(m) => return SubtitleResult { success: false, message: m, data: None },
        };
        let started = std::time::Instant::now();
        let out = tasks::run_task(&t, &mgr);
        let _ = store.append_history(&id, tasks::now_ms(), &out, "manual");
        let entry = if out.success {
            format!("task {} ({}) run manually — executed: ok ({:.1}s)", t.task_id, t.kind, started.elapsed().as_secs_f64())
        } else {
            format!("task {} ({}) run manually — failed: {}", t.task_id, t.kind, out.message)
        };
        record_action(&log, entry.clone());
        // Correo de resultado si la tarea eligió una credencial guardada.
        if t.notify_config_id.is_some() {
            let note = notify_task_by_email(&smtp, &t, &out).unwrap_or_else(|e| e);
            println!("✉ [tasks] {} — {}", t.task_id, note);
            record_action(&log, format!("task {} notification — {}", t.task_id, note));
        }
        SubtitleResult {
            success: out.success,
            message: out.message,
            data: Some(serde_json::json!({ "task_id": t.task_id, "exit_code": out.exit_code })),
        }
    }).await;
    match result {
        Ok(res) => HttpResponse::Ok().json(res),
        Err(e) => internal_task_error(e),
    }
}

/// GET /api/tasks/scripts — scripts discoverables en scripts/ + sus
/// manifiestos (campos dinámicos del formulario en el dashboard).
async fn list_task_scripts() -> impl Responder {
    let scripts = tasks::list_scripts();
    HttpResponse::Ok().json(serde_json::json!({
        "success": true,
        "count": scripts.len(),
        "scripts": scripts,
    }))
}

/// Envía el correo de resultado de una tarea usando UNA credencial SMTP ya
/// guardada (el password se descifra desde el store). Best-effort: los fallos
/// de notificación NO cambian el resultado de la tarea, solo se registran.
fn notify_task_by_email(smtp: &SmtpStoreData, t: &tasks::PipelineTask, outcome: &tasks::TaskOutcome) -> Result<String, String> {
    let cid = t.notify_config_id.as_deref().ok_or("sin notify_config_id")?;
    let to = t.notify_to.as_deref().filter(|s| !s.is_empty()).ok_or("sin notify_to")?;
    let snap = {
        let store = smtp_lock(smtp);
        let cfg = store.find(cid).cloned().ok_or(format!("credencial SMTP '{}' no existe", cid))?;
        let secret = store.secret(cid).ok_or_else(|| format!("credencial '{}' sin contraseña guardada", cid))?.to_string();
        (cfg, secret)
    };
    let status = if outcome.success { "OK ✓" } else { "FALLO ✗" };
    let target = if let Some(u) = &t.url {
        u.clone()
    } else if let Some(c) = &t.command {
        format!("$ {}", c)
    } else {
        let mut s = t.script.clone().unwrap_or_default();
        for a in &t.args {
            s.push(' ');
            s.push_str(a);
        }
        for p in &t.params {
            s.push_str(&format!(" --{} {}", p.name, p.value));
        }
        s
    };
    let subject = format!("[Heartbeat] Tarea {} {}: {}", t.task_id, status, t.kind);
    let body = format!(
        "Resultado de tarea programada\n\n\
         ID:      {}\n\
         Tipo:    {}\n\
         Objetivo: {}\n\
         Plan:    {}\n\
         Estado:  {} (exit_code={})\n\
         Mensaje: {}\n\
         Fecha:   {}\n",
        t.task_id,
        t.kind,
        target,
        t.schedule_mode,
        status,
        outcome.exit_code.unwrap_or(-1),
        outcome.message,
        heartbeat::timestamp_utc(),
    );
    smtp::send_smtp_email(&snap.0.host, snap.0.port, &snap.0.username, &snap.1, snap.0.tls, to, &subject, &body, None)
        .map(|resp| format!("notificación enviada a {} ({})", to, resp))
        .map_err(|e| format!("notificación falló: {}", e))
}

async fn delete_task(task_id: web::Path<String>, waker: web::Data<TimerWaker>) -> impl Responder {
    let id = task_id.into_inner();
    let w = waker.0.clone();
    let result = task::spawn_blocking(move || -> SubtitleResult {
        match tasks::TaskStore::new().delete(&id) {
            Ok(()) => SubtitleResult { success: true, message: format!("Tarea {} eliminada", id), data: None },
            Err(m) => SubtitleResult { success: false, message: m, data: None },
        }
    }).await;
    match result {
        Ok(res) => {
            if res.success {
                w.notify_waiters();
            }
            HttpResponse::Ok().json(res)
        }
        Err(e) => internal_task_error(e),
    }
}

// ── SMTP outgoing-mail API ────────────────────────────────────────
//
// Stores SMTP account metadata (persisted secret-free in
// config/smtp_configs.json, mode 0600) plus passwords encrypted at rest in
// config/smtp_secrets.enc (AES-256-GCM under config/smtp_master.key, 0600):
// the "secrets" pattern ported from the previous heartbeat prototype — a
// password is never logged, never returned by an endpoint (only a
// `has_password` flag is) and survives restarts so scheduled sends work
// unattended.
//
// SMTP-only by design: sending a notification needs no IMAP.
//
// Future hook: `smtp::send_smtp_email()` is the reusable entry point for the
// planned "email a stored credential's account when a scheduled task
// completes" notification — the schedulers below can call it with the
// config id + stored (decrypted) secret of a stored account.

#[derive(Deserialize)]
struct SmtpAddInput {
    label: String,
    host: String,
    port: u16,
    username: String,
    password: String,
    #[serde(default = "default_smtp_tls")]
    tls: bool,
}

fn default_smtp_tls() -> bool { true }

#[derive(Deserialize)]
struct SmtpPasswordInput {
    password: String,
}

/// JSON shape for one dynamic script input (dashboard form → API).
#[derive(Deserialize)]
struct TaskParamInput {
    name: String,
    #[serde(default)]
    value: String,
}

#[derive(Deserialize, Clone)]
struct SmtpAttachmentInput {
    filename: String,
    data_base64: String,
}

#[derive(Deserialize)]
struct SmtpSendInput {
    /// Optional attachments (local API/scripts). Content in standard base64.
    #[serde(default)]
    attachments: Vec<SmtpAttachmentInput>,
    config_id: String,
    to: String,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    body: String,
    /// Optional HTML alternative part (multipart/alternative). Empty = plain text.
    #[serde(default)]
    html: String,
}

type SmtpStoreData = web::Data<std::sync::Mutex<smtp::SmtpStore>>;

/// Audit 2026-12-14 (F2): AUTH LOGIN over plain TCP only base64-encodes the
/// password — that is NOT encryption. Any operation running without STARTTLS
/// gets this warning appended to its response message.
fn plaintext_tls_warning(tls: bool) -> &'static str {
    if tls {
        ""
    } else {
        " WARNING: STARTTLS disabled — the password crosses the network in clear TCP (base64 is NOT encryption); enable TLS for anything beyond a trusted local server."
    }
}

fn smtp_err(status: actix_web::http::StatusCode, msg: String) -> HttpResponse {
    HttpResponse::build(status).json(serde_json::json!({ "success": false, "message": msg }))
}

fn smtp_lock(store: &SmtpStoreData) -> std::sync::MutexGuard<'_, smtp::SmtpStore> {
    // A poisoned lock must not take the server down; the store has no
    // invariant beyond its contents.
    store.lock().unwrap_or_else(|e| e.into_inner())
}

async fn smtp_list(store: SmtpStoreData) -> impl Responder {
    let store = smtp_lock(&store);
    let mut v = store.list_json();
    if let Some(obj) = v.as_object_mut() {
        obj.insert("success".to_string(), serde_json::json!(true));
    }
    HttpResponse::Ok().json(v)
}

async fn smtp_add(input: web::Json<SmtpAddInput>, store: SmtpStoreData) -> impl Responder {
    let input = input.into_inner();

    // Field validation first: malformed input never reaches the network.
    if let Err(msg) = smtp::validate_smtp_input(&input.label, &input.host, input.port, &input.username, &input.password) {
        return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, msg);
    }

    let (label, host, port, username, password, tls) = (
        input.label, input.host, input.port, input.username, input.password, input.tls,
    );

    // Audit point 4: blocking network I/O runs on a dedicated thread.
    // (Clone for the closure so the originals survive for the store insert.)
    let verified = {
        let (h, u, p) = (host.clone(), username.clone(), password.clone());
        task::spawn_blocking(move || {
            smtp::verify_smtp_connection(&h, port, &u, &p, tls)
        }).await
    };

    match verified {
        Ok(Ok(greeting)) => {
            let mut store = smtp_lock(&store);
            let cfg = store.add_verified_config(label, host, port, username, password, tls, greeting);
            HttpResponse::Ok().json(serde_json::json!({
                "success": true,
                "message": format!("SMTP account '{}' verified and saved (password encrypted at rest, survives restarts){}", cfg.label, plaintext_tls_warning(tls)),
                "config_id": cfg.id,
            }))
        }
        Ok(Err(e)) => smtp_err(actix_web::http::StatusCode::BAD_GATEWAY, format!("SMTP verification failed: {}", e)),
        Err(e) => internal_task_error(e),
    }
}

async fn smtp_delete(config_id: web::Path<String>, store: SmtpStoreData) -> impl Responder {
    let id = config_id.into_inner();
    if !smtp::valid_smtp_id(&id) {
        return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, "Invalid SMTP config id".to_string());
    }
    let mut store = smtp_lock(&store);
    if store.delete_config(&id) {
        HttpResponse::Ok().json(serde_json::json!({ "success": true, "message": "SMTP account and its secret deleted" }))
    } else {
        smtp_err(actix_web::http::StatusCode::NOT_FOUND, "Unknown SMTP config id".to_string())
    }
}

async fn smtp_set_password(
    config_id: web::Path<String>,
    input: web::Json<SmtpPasswordInput>,
    store: SmtpStoreData,
) -> impl Responder {
    let id = config_id.into_inner();
    if !smtp::valid_smtp_id(&id) {
        return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, "Invalid SMTP config id".to_string());
    }
    let password = input.into_inner().password;
    if password.is_empty() {
        return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, "password must not be empty".to_string());
    }

    // Snapshot the config under the lock, then verify OFF the lock.
    let cfg = { smtp_lock(&store).find(&id).cloned() };
    let cfg = match cfg {
        Some(c) => c,
        None => return smtp_err(actix_web::http::StatusCode::NOT_FOUND, "Unknown SMTP config id".to_string()),
    };

    let (host, port, username, tls) = (cfg.host.clone(), cfg.port, cfg.username.clone(), cfg.tls);
    let verified = {
        let p = password.clone();
        task::spawn_blocking(move || {
            smtp::verify_smtp_connection(&host, port, &username, &p, tls)
        }).await
    };

    match verified {
        Ok(Ok(_)) => {
            let mut store = smtp_lock(&store);
            if store.set_secret(&id, password) {
                HttpResponse::Ok().json(serde_json::json!({ "success": true, "message": format!("Password verified and stored encrypted on disk (survives restarts){}", plaintext_tls_warning(tls)) }))
            } else {
                smtp_err(actix_web::http::StatusCode::NOT_FOUND, "Unknown SMTP config id".to_string())
            }
        }
        Ok(Err(e)) => smtp_err(actix_web::http::StatusCode::BAD_GATEWAY, format!("SMTP verification failed: {}", e)),
        Err(e) => internal_task_error(e),
    }
}

async fn smtp_send(input: web::Json<SmtpSendInput>, store: SmtpStoreData) -> impl Responder {
    let input = input.into_inner();

    if !smtp::valid_smtp_id(&input.config_id) {
        return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, "Invalid SMTP config id".to_string());
    }
    // A list is allowed here too: several RCPT TO, one message.
    if let Err(msg) = smtp::validate_recipient_list(&input.to) {
        return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, msg);
    }
    if input.subject.len() > 1000 || input.body.len() > 1_000_000 || input.html.len() > 1_000_000 {
        return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, "subject/body/html too large".to_string());
    }
    // Attachments: validate count, filename and decoded size bounds.
    if input.attachments.len() > 10 {
        return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, "too many attachments (max 10)".to_string());
    }
    let mut attachments: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total_att: usize = 0;
    for a in &input.attachments {
        let name: String = a
            .filename
            .chars()
            .rev()
            .take_while(|c| *c != '/' && *c != '\\')
            .collect::<String>()
            .chars()
            .rev()
            .filter(|c| *c != '"' && !c.is_control())
            .collect();
        if name.is_empty() || name.len() > 100 {
            return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, "invalid attachment filename".to_string());
        }
        let data = match smtp::base64_decode(&a.data_base64) {
            Ok(d) => d,
            Err(_) => return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, "attachment not valid base64".to_string()),
        };
        if data.len() > 8 * 1024 * 1024 {
            return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, "attachment too large (max 8 MB each)".to_string());
        }
        total_att += data.len();
        if total_att > 20 * 1024 * 1024 {
            return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, "attachments exceed 20 MB total".to_string());
        }
        attachments.push((name, data));
    }

    // Snapshot config + secret under the lock, send OFF the lock.
    let snap = {
        let store = smtp_lock(&store);
        store.find(&input.config_id).map(|c| {
            (c.clone(), store.secret(&c.id).map(|s| s.to_string()))
        })
    };
    let (cfg, secret) = match snap {
        Some(pair) => pair,
        None => return smtp_err(actix_web::http::StatusCode::NOT_FOUND, "Unknown SMTP config id".to_string()),
    };
    let password = match secret {
        Some(p) => p,
        None => {
            return smtp_err(
                actix_web::http::StatusCode::CONFLICT,
                "No password stored for this account (config/smtp_secrets.enc missing, corrupt, or the master key is unavailable). Re-enter it via POST /api/smtp/configs/<id>/password".to_string(),
            )
        }
    };

    let (host, port, username, tls) = (cfg.host, cfg.port, cfg.username, cfg.tls);
    let (to, subject, body, html) = (input.to, input.subject, input.body, input.html);
    let sent = {
        // Clone for the blocking closure; the originals feed the response.
        let (t, s, b, p) = (to.clone(), subject.clone(), body.clone(), password.clone());
        let h = html.clone();
        let att = attachments.clone();
        task::spawn_blocking(move || {
            smtp::send_smtp_email_with(&host, port, &username, &p, tls, &t, &s, &b, if h.is_empty() { None } else { Some(&h) }, &att)
        }).await
    };

    match sent {
        Ok(Ok(server_resp)) => HttpResponse::Ok().json(serde_json::json!({
            "success": true,
            "attachments_sent": attachments.len(),
            "message": format!("Email sent to {} (server accepted after DATA: {}){}", to, server_resp, plaintext_tls_warning(tls)),
        })),
        Ok(Err(e)) => smtp_err(actix_web::http::StatusCode::BAD_GATEWAY, format!("SMTP send failed: {}", e)),
        Err(e) => internal_task_error(e),
    }
}

/// Registra una acción en el log compartido (convención 2026-12-05,
/// restaurada 2026-12-15). Tolerante a mutex envenenado: un fallo de
/// logging nunca debe detener el scheduler.
fn record_action(log: &ActionLogShared, entry: String) {
    if let Ok(mut l) = log.lock() {
        l.record(entry);
    }
}

// ── Background scheduler task ────────────────────────────────────────
async fn schedule_scheduler_loop(action_log: ActionLogShared) {
    println!("📅 Scheduler loop started (checks every 5 minutes)");
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(300)).await; // 5 min

        // All pipeline calls are blocking (Python/yt-dlp subprocesses): run
        // the whole sweep on a dedicated blocking thread so tokio workers
        // are never stalled.
        let log = action_log.clone();
        let result = task::spawn_blocking(move || {
            let mgr = pipeline::YoutubePipelineManager::new();

            // ── Check subtitle schedules ─────────────────────────────────
            let task_list = mgr.list_schedules();

            for task in &task_list.tasks {
                if !task.enabled { continue; }

                // Audit point 6: honour interval_minutes via last_run/next_run timestamps.
                if task.interval_minutes > 0 {
                    if !pipeline::task_due(&task.next_run, now_epoch_secs()) { continue; }
                    println!("⏰ Running scheduled subtitle task: {} (interval: {} min)", task.task_id, task.interval_minutes);

                    match mgr.execute_task(&task.task_id) {
                        Ok(dl_result) => {
                            if dl_result.success {
                                println!("   ✅ Subtitle task {} completed successfully", task.task_id);
                                record_action(&log, format!("scheduled subtitle task {} executed: ok", task.task_id));
                            } else {
                                let err = dl_result.error.clone().unwrap_or_default();
                                println!("   ⚠️  Subtitle task {} failed: {}", task.task_id, err);
                                record_action(&log, format!("scheduled subtitle task {} failed: {}", task.task_id, err));
                            }
                        }
                        Err(e) => {
                            println!("   ⚠️  Subtitle task {} execution error: {}", task.task_id, e);
                            record_action(&log, format!("scheduled subtitle task {} execution error: {}", task.task_id, e));
                        }
                    }
                    // Audit point 6: record the run so the next one honours the interval.
                    if let Err(e) = mgr.mark_task_run(&task.task_id, false) {
                        println!("   ⚠️  Could not update subtitle task {} timestamp: {}", task.task_id, e);
                    }
                }
            }

            // ── Check MP3 schedules ──────────────────────────────────────
            let mp3_task_list = mgr.list_mp3_schedules();

            for task in &mp3_task_list.tasks {
                if !task.enabled { continue; }

                // Audit point 6: honour interval_minutes via last_run/next_run timestamps.
                if task.interval_minutes > 0 {
                    if !pipeline::task_due(&task.next_run, now_epoch_secs()) { continue; }
                    println!("⏰ Running scheduled MP3 task: {} (interval: {} min)", task.task_id, task.interval_minutes);

                    match mgr.execute_mp3_task(&task.task_id) {
                        Ok(dl_result) => {
                            if dl_result.success {
                                println!("   ✅ MP3 task {} completed successfully", task.task_id);
                                record_action(&log, format!("scheduled mp3 task {} executed: ok", task.task_id));
                            } else {
                                let err = dl_result.error.clone().unwrap_or_default();
                                println!("   ⚠️  MP3 task {} failed: {}", task.task_id, err);
                                record_action(&log, format!("scheduled mp3 task {} failed: {}", task.task_id, err));
                            }
                        }
                        Err(e) => {
                            println!("   ⚠️  MP3 task {} execution error: {}", task.task_id, e);
                            record_action(&log, format!("scheduled mp3 task {} execution error: {}", task.task_id, e));
                        }
                    }
                    // Audit point 6: record the run so the next one honours the interval.
                    if let Err(e) = mgr.mark_task_run(&task.task_id, true) {
                        println!("   ⚠️  Could not update MP3 task {} timestamp: {}", task.task_id, e);
                    }
                }
            }
        }).await;

        if let Err(e) = result {
            eprintln!("⚠️  Scheduler blocking task failed: {}", e);
        }
    }
}

// ── Address book (libreta de contactos) ────────────────────────
//
// Saved recipients {name, email} in config/contacts.json (plain metadata,
// no secrets). The Tareas tab fills its recipient dropdown from here instead
// of typing addresses by hand; several contacts can be selected at once.

type ContactsData = web::Data<std::sync::Mutex<Vec<smtp::Contact>>>;
const CONTACTS_MAX: usize = 200;

fn contacts_path() -> std::path::PathBuf {
    project_root().join("config").join("contacts.json")
}

/// Load the address book; a missing or corrupt file degrades to empty
/// (the server must not fail to boot over a bad contacts file).
fn load_contacts() -> Vec<smtp::Contact> {
    std::fs::read(contacts_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<smtp::Contact>>(&b).ok())
        .unwrap_or_default()
}

/// Persist atomically (tmp + fsync + rename), same pattern as heartbeat.json.
fn save_contacts(list: &[smtp::Contact]) -> std::io::Result<()> {
    let path = contacts_path();
    let tmp = path.with_file_name("contacts.json.tmp");
    let body = serde_json::to_string_pretty(list).unwrap_or_else(|_| "[]".to_string());
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)?;
        f.write_all(body.as_bytes())?;
        let _ = f.sync_all();
        // Round 5 (S6): personal data (emails/names) — keep 0600 like the
        // rest of config/ even though the directory itself is 0700.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
    }
    std::fs::rename(&tmp, &path)
}

#[derive(Deserialize)]
struct ContactInput {
    name: String,
    email: String,
}

async fn contacts_list(store: ContactsData) -> impl Responder {
    let list = store.lock().unwrap_or_else(|e| e.into_inner());
    HttpResponse::Ok().json(serde_json::json!({
        "success": true,
        "count": list.len(),
        "contacts": *list,
    }))
}

async fn contacts_add(input: web::Json<ContactInput>, store: ContactsData) -> impl Responder {
    let input = input.into_inner();
    let contact = match smtp::validate_contact(&input.name, &input.email) {
        Ok(c) => c,
        Err(msg) => return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, msg),
    };
    let mut list = store.lock().unwrap_or_else(|e| e.into_inner());
    if list.iter().any(|c| c.email.eq_ignore_ascii_case(&contact.email)) {
        return smtp_err(actix_web::http::StatusCode::CONFLICT, "Ya existe un contacto con ese email".to_string());
    }
    if list.len() >= CONTACTS_MAX {
        return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, format!("máximo {} contactos guardados", CONTACTS_MAX));
    }
    list.push(contact.clone());
    if let Err(e) = save_contacts(&list) {
        return smtp_err(actix_web::http::StatusCode::INTERNAL_SERVER_ERROR, format!("no se pudo persistir config/contacts.json: {}", e));
    }
    HttpResponse::Ok().json(serde_json::json!({ "success": true, "contact": contact }))
}

async fn contacts_delete(email: web::Path<String>, store: ContactsData) -> impl Responder {
    let email = email.into_inner();
    let mut list = store.lock().unwrap_or_else(|e| e.into_inner());
    let before = list.len();
    list.retain(|c| !c.email.eq_ignore_ascii_case(email.trim()));
    if list.len() == before {
        return smtp_err(actix_web::http::StatusCode::NOT_FOUND, format!("no hay contacto con email '{}'", email));
    }
    if let Err(e) = save_contacts(&list) {
        return smtp_err(actix_web::http::StatusCode::INTERNAL_SERVER_ERROR, format!("no se pudo persistir config/contacts.json: {}", e));
    }
    HttpResponse::Ok().json(serde_json::json!({ "success": true, "count": list.len() }))
}

// ── Generic task scheduler (deadline-driven, ms precision) ─────────
//
// Complements the legacy 5-minute sweep: sleeps until the earliest task
// deadline (capped at 5 s so a missed waker notification can't delay a
// task much), then runs everything due — interval / timer / datetime.
// Outcomes go to the action log (convención 2026-12-05). One-shot tasks
// are marked `completed` BEFORE running so a crash mid-download can't
// re-fire them; interval tasks record `last_run_ms` after the attempt and
// their phase is ANCHORED to the creation time (next due = próxima
// ocurrencia de created_at + n*periodo), así una ejecución tardía o manual
// no desplaza el horario original. Un slot vencido más de
// CATCH_UP_GRACE_MS en una tarea con catch_up=false se consume sin ejecutar.
// ── Recordatorios y cumpleaños (config/events.json) ─────────────────
//
// Eventos de calendario: un "recordatorio" dispara una vez en run_at_ms;
// un "cumpleanos" recurs cada año en month/day (hora local opcional para
// el correo). El scheduler avisa los vencidos (catch-up tras apagón
// incluido) con el mismo patrón de credenciales guardadas que las tareas;
// last_notified_ms garantiza un solo disparo por ocurrencia.

type EventsData = web::Data<std::sync::Mutex<Vec<events::CalendarEvent>>>;

fn events_path() -> std::path::PathBuf {
    project_root().join("config").join("events.json")
}

fn load_events() -> Vec<events::CalendarEvent> {
    std::fs::read(events_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<events::CalendarEvent>>(&b).ok())
        .unwrap_or_default()
}

fn save_events(list: &[events::CalendarEvent]) -> std::io::Result<()> {
    let path = events_path();
    let tmp = path.with_file_name("events.json.tmp");
    let body = serde_json::to_string_pretty(list).unwrap_or_else(|_| "[]".to_string());
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)?;
        f.write_all(body.as_bytes())?;
        let _ = f.sync_all();
        // Round 5 (S6): birthdays/titles are personal data — 0600.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
    }
    std::fs::rename(&tmp, &path)
}

#[derive(Deserialize)]
struct EventInput {
    kind: String,
    title: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    run_at_ms: Option<u64>,
    #[serde(default)]
    month: Option<u32>,
    #[serde(default)]
    day: Option<u32>,
    #[serde(default)]
    time_hhmm: Option<String>,
    #[serde(default)]
    notify_config_id: Option<String>,
    #[serde(default)]
    notify_to: Option<String>,
}

async fn events_list(store: EventsData) -> impl Responder {
    let list = store.lock().unwrap_or_else(|e| e.into_inner());
    HttpResponse::Ok().json(serde_json::json!({
        "success": true,
        "events": list.clone(),
    }))
}

async fn events_add(
    input: web::Json<EventInput>,
    store: EventsData,
    smtp: SmtpStoreData,
    waker: web::Data<TimerWaker>,
) -> impl Responder {
    let input = input.into_inner();
    let now = tasks::now_ms();
    let valid = events::validate(
        &input.kind, &input.title, &input.notes,
        input.run_at_ms, input.month, input.day, input.time_hhmm.as_deref(),
        input.notify_config_id.as_deref(), input.notify_to.as_deref(),
        now,
        |cid| smtp_lock(&smtp).find(cid).is_some(),
    );
    let (kind, title, notes, run_at_ms, month, day, time_hhmm) = match valid {
        Ok(v) => v,
        Err(msg) => return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, msg),
    };
    let ev = events::CalendarEvent {
        id: events::new_id(now),
        kind, title, notes, run_at_ms, month, day, time_hhmm,
        notify_config_id: input.notify_config_id,
        notify_to: input.notify_to,
        created_at_ms: now,
        last_notified_ms: None,
    };
    let resp;
    {
        let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= events::EVENTS_MAX {
            return smtp_err(actix_web::http::StatusCode::BAD_REQUEST, format!("límite de {} eventos alcanzado", events::EVENTS_MAX));
        }
        guard.push(ev.clone());
        if save_events(&guard).is_err() {
            guard.pop();
            return smtp_err(actix_web::http::StatusCode::INTERNAL_SERVER_ERROR, "no se pudo persistir events.json".to_string());
        }
        resp = HttpResponse::Ok().json(serde_json::json!({
            "success": true,
            "message": format!("evento {} guardado", ev.id),
            "event": ev,
        }));
    }
    waker.0.notify_waiters(); // que el scheduler evalúe el evento ya (catch-up)
    resp
}

async fn events_delete(event_id: web::Path<String>, store: EventsData) -> impl Responder {
    let id = event_id.into_inner();
    let removed = {
        let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
        let before = guard.len();
        guard.retain(|e| e.id != id);
        if guard.len() == before {
            None
        } else {
            match save_events(&guard) {
                Ok(()) => Some(true),
                Err(_) => Some(false),
            }
        }
    };
    match removed {
        Some(true) => HttpResponse::Ok().json(serde_json::json!({ "success": true, "message": format!("evento {} eliminado", id) })),
        Some(false) => smtp_err(actix_web::http::StatusCode::INTERNAL_SERVER_ERROR, "no se pudo persistir events.json".to_string()),
        None => smtp_err(actix_web::http::StatusCode::NOT_FOUND, format!("evento '{}' no existe", id)),
    }
}

/// Email de un evento vencido (mismo patrón secrets que notify_task_by_email).
fn send_event_email(smtp: &SmtpStoreData, ev: &events::CalendarEvent) -> Result<String, String> {
    let cid = ev.notify_config_id.as_deref().ok_or("sin notify_config_id")?;
    let to = ev.notify_to.as_deref().filter(|s| !s.is_empty()).ok_or("sin notify_to")?;
    let snap = {
        let store = smtp_lock(smtp);
        let cfg = store.find(cid).cloned().ok_or(format!("credencial SMTP '{}' no existe", cid))?;
        let secret = store.secret(cid).ok_or_else(|| format!("credencial '{}' sin contraseña guardada", cid))?.to_string();
        (cfg, secret)
    };
    let icon = if ev.kind == "cumpleanos" { "🎂" } else { "🔔" };
    let subject = format!("[Heartbeat] {} {}", icon, ev.title);
    let body = format!(
        "Recordatorio programado\n\n\
         Tipo:   {}\n\
         Título: {}\n\
         Notas:  {}\n\
         Fecha:  {}\n",
        ev.kind, ev.title,
        if ev.notes.is_empty() { "—".to_string() } else { ev.notes.clone() },
        heartbeat::timestamp_utc(),
    );
    smtp::send_smtp_email(&snap.0.host, snap.0.port, &snap.0.username, &snap.1, snap.0.tls, to, &subject, &body, None)
        .map(|resp| format!("enviado a {} ({})", to, resp))
        .map_err(|e| format!("envío falló: {}", e))
}

/// Marca los eventos vencidos del tick: envía correo (si toca) y anota
/// last_notified_ms + action log. Best-effort: nunca debe tumbar el loop.
fn notify_due_events(events_store: &EventsData, smtp: &SmtpStoreData, log: &ActionLogShared, now: u64) {
    let offset = events::local_offset_secs();
    let due = {
        let guard = events_store.lock().unwrap_or_else(|e| e.into_inner());
        events::due_event_indices(&guard, now, offset)
            .into_iter()
            .filter_map(|i| {
                let occ = events::due_occurrence_ms(&guard[i], now, offset)?;
                Some((guard[i].clone(), occ))
            })
            .collect::<Vec<_>>()
    };
    for (ev, occ) in due {
        let wants_mail = ev.notify_config_id.is_some();
        let note = if wants_mail {
            send_event_email(smtp, &ev).unwrap_or_else(|e| format!("AVISO: {}", e))
        } else {
            "solo calendario (sin correo)".to_string()
        };
        {
            let mut guard = events_store.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(e2) = guard.iter_mut().find(|e| e.id == ev.id) {
                e2.last_notified_ms = Some(occ);
            }
            let snap = guard.clone();
            let _ = save_events(&snap); // best-effort; el log queda como rastro
        }
        let icon = if ev.kind == "cumpleanos" { "🎂" } else { "🔔" };
        let entry = format!("evento {} {} ({}) — {}", icon, ev.title, ev.id, note);
        record_action(log, entry.clone());
        println!("📅 [events] {}", entry);
    }
}

async fn task_scheduler_loop(action_log: ActionLogShared, waker: std::sync::Arc<tokio::sync::Notify>, smtp_store: SmtpStoreData, events_store: EventsData) {
    println!("⏰ Generic task scheduler started (interval + timer + datetime, ms-precision)");
    loop {
        let log = action_log.clone();
        let smtp = smtp_store.clone();
        let evs = events_store.clone();
        let wait_ms = task::spawn_blocking(move || -> u64 {
            let store = tasks::TaskStore::new();
            let mgr = pipeline::YoutubePipelineManager::new();
            let now = tasks::now_ms();
            // Recordatorios/cumples vencidos (catch-up incluido) antes que nada.
            notify_due_events(&evs, &smtp, &log, now);
            let all = store.list();
            let due: Vec<String> = all.tasks.iter()
                .filter(|t| tasks::task_is_due(t, now))
                .map(|t| t.task_id.clone())
                .collect();
            if due.is_empty() {
                return tasks::next_wakeup_ms(&all.tasks, now)
                    .map(|ms| ms.saturating_sub(now))
                    .unwrap_or(5_000);
            }
            for id in &due {
                let t = match store.get(id) {
                    Ok(t) => t,
                    Err(_) => continue, // deleted between list and get
                };
                let one_shot = t.schedule_mode != "interval";
                // catch_up=false: un hueco vencido (servidor detenido o
                // bloqueado más allá de CATCH_UP_GRACE_MS) se consume sin
                // ejecutar — la fase avanza y queda rastro en el log.
                if t.is_missed(now, tasks::CATCH_UP_GRACE_MS) && !t.catch_up {
                    let skipped = tasks::TaskOutcome {
                        success: true,
                        message: "slot omitido: vencido durante la detención y catch_up=false".to_string(),
                        exit_code: None,
                    };
                    if one_shot {
                        let _ = store.mark_completed(&t.task_id);
                    } else {
                        let _ = store.mark_interval_run(&t.task_id, now);
                    }
                    let _ = store.append_history(&t.task_id, now, &skipped, "programada");
                    let entry = format!(
                        "task {} ({}) scheduled run — slot vencido sin catch-up, omitida",
                        t.task_id, t.kind
                    );
                    record_action(&log, entry.clone());
                    println!("⏰ [tasks] {}", entry);
                    continue;
                }
                if one_shot {
                    let _ = store.mark_completed(&t.task_id); // crash guard: never re-fire
                }
                let outcome = tasks::run_task(&t, &mgr);
                let finished = tasks::now_ms();
                if one_shot {
                    let _ = store.mark_completed_run(&t.task_id, finished, &outcome);
                } else {
                    let _ = store.mark_interval_run(&t.task_id, finished);
                }
                let _ = store.append_history(&t.task_id, finished, &outcome, "programada");
                let detail = if outcome.success {
                    "executed: ok".to_string()
                } else {
                    format!("failed: {}", outcome.message)
                };
                let entry = format!("task {} ({}) scheduled run — {}", t.task_id, t.kind, detail);
                record_action(&log, entry.clone());
                println!("⏰ [tasks] {}", entry);
                // Correo de resultado si la tarea eligió una credencial guardada.
                if t.notify_config_id.is_some() {
                    let note = notify_task_by_email(&smtp, &t, &outcome).unwrap_or_else(|e| e);
                    println!("✉ [tasks] {} — {}", t.task_id, note);
                    record_action(&log, format!("task {} notification — {}", t.task_id, note));
                }
            }
            0 // re-check immediately: others may have come due while running
        }).await.unwrap_or(5_000);

        let d = std::time::Duration::from_millis(wait_ms.clamp(50, 5_000));
        tokio::select! {
            _ = tokio::time::sleep(d) => {}
            _ = waker.notified() => {}
        }
    }
}

// ── Main ─────────────────────────────────────────────────────────────
// ── Heartbeat refresh-rate control (runtime-adjustable + persisted) ──
//
// The loop period is shared through an AtomicU64 so the API can change it
// without restarting the server. The value is persisted in
// config/heartbeat.json (mode 0600, atomic tmp+fsync+rename — same pattern
// as the SMTP configs) so it survives restarts.

/// Newtype wrappers: actix keys `app_data` by TYPE, so two separate
/// `Data<AtomicU64>` registrations would collide (the second shadows the
/// first and both extractors would share one counter). Distinct types keep
/// the refresh rate and the cycle counter independent.
pub struct HbInterval(pub AtomicU64);
pub struct HbCycle(pub AtomicU64);

const HB_DEFAULT_INTERVAL_MS: u64 = 600;
const HB_MIN_INTERVAL_MS: u64 = 50;
const HB_MAX_INTERVAL_MS: u64 = 60_000;

fn hb_config_path() -> std::path::PathBuf {
    project_root().join("config").join("heartbeat.json")
}

/// Load the persisted refresh rate; falls back to the default on any
/// problem (missing/corrupt file or out-of-range value).
fn load_hb_interval() -> u64 {
    if let Ok(txt) = fs::read_to_string(hb_config_path()) {
        match serde_json::from_str::<serde_json::Value>(&txt) {
            Ok(v) => {
                if let Some(ms) = v.get("interval_ms").and_then(|x| x.as_u64()) {
                    if (HB_MIN_INTERVAL_MS..=HB_MAX_INTERVAL_MS).contains(&ms) {
                        return ms;
                    }
                    println!(
                        "⚠ heartbeat.json interval_ms {} out of range ({}..={}): using default",
                        ms, HB_MIN_INTERVAL_MS, HB_MAX_INTERVAL_MS
                    );
                } else {
                    println!("⚠ heartbeat.json has no valid interval_ms: using default");
                }
            }
            Err(_) => println!("⚠ heartbeat.json corrupt: using default interval"),
        }
    }
    HB_DEFAULT_INTERVAL_MS
}

/// Persist the refresh rate atomically (tmp + fsync + rename), mode 0600.
fn save_hb_interval(ms: u64) -> std::io::Result<()> {
    let path = hb_config_path();
    let tmp = path.with_file_name("heartbeat.json.tmp");
    let body = serde_json::json!({ "interval_ms": ms }).to_string();
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        f.write_all(body.as_bytes())?;
        let _ = f.sync_all();
    }
    std::fs::rename(&tmp, &path)
}

#[derive(Deserialize)]
struct HbIntervalInput {
    interval_ms: u64,
}

/// GET /api/heartbeat/log — action log (convención 2026-12-05, restaurada
/// el 2026-12-15): cada ejecución/fallo de tarea programada detectado por el
/// sweep periódico, con timestamp UTC; máximo 1000 entradas (las más
/// antiguas se descartan). Los ticks/sweeps sin acciones NO registran nada,
/// así que un log vacío justo después de arrancar es lo normal.
async fn get_heartbeat_log(log: web::Data<ActionLogShared>) -> HttpResponse {
    match log.lock() {
        Ok(l) => HttpResponse::Ok().json(serde_json::json!({
            "success": true,
            "count": l.len(),
            "cap": l.cap(),
            "entries": l.entries(),
        })),
        Err(_) => HttpResponse::Ok().json(serde_json::json!({
            "success": true,
            "count": 0,
            "cap": ACTION_LOG_CAP,
            "entries": [],
        })),
    }
}

/// Shared handle del action log (type alias para el extractor de actix).
type ActionLogShared = std::sync::Arc<std::sync::Mutex<ActionLog>>;

/// GET /api/heartbeat — current refresh rate + live cycle counter.
async fn get_heartbeat_status(
    interval: web::Data<HbInterval>,
    cycle: web::Data<HbCycle>,
) -> impl Responder {
    HttpResponse::Ok().json(serde_json::json!({
        "success": true,
        "interval_ms": interval.0.load(Ordering::Relaxed),
        "cycle_number": cycle.0.load(Ordering::Relaxed),
        "min_interval_ms": HB_MIN_INTERVAL_MS,
        "max_interval_ms": HB_MAX_INTERVAL_MS,
        "persisted_to": "config/heartbeat.json",
    }))
}

/// POST /api/heartbeat/interval — body {"interval_ms": n}.
async fn set_heartbeat_interval(
    payload: web::Json<HbIntervalInput>,
    interval: web::Data<HbInterval>,
) -> impl Responder {
    let ms = payload.interval_ms;
    if !(HB_MIN_INTERVAL_MS..=HB_MAX_INTERVAL_MS).contains(&ms) {
        return HttpResponse::BadRequest().json(serde_json::json!({
            "success": false,
            "message": format!(
                "interval_ms must be between {} and {}",
                HB_MIN_INTERVAL_MS, HB_MAX_INTERVAL_MS
            ),
        }));
    }
    interval.0.store(ms, Ordering::Relaxed);
    if let Err(e) = save_hb_interval(ms) {
        // Best-effort persistence: the in-memory change still applies.
        println!("⚠ heartbeat interval not persisted: {}", e);
    }
    println!("❤️ Heartbeat refresh rate changed to {}ms", ms);
    HttpResponse::Ok().json(serde_json::json!({
        "success": true,
        "interval_ms": ms,
        "message": format!("Heartbeat refresh rate set to {}ms (persisted)", ms),
    }))
}

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    println!("=== Heartbeat System Started ===");
    let api_token = load_api_token();
    // N1: log only a fingerprint; the full token stays in config/api_token.
    let fp: String = api_token.chars().take(8).collect();
    println!("🔐 API token: {}… (fingerprint; full value in config/api_token)", fp);
    println!("   (every /api/* request must send it as the 'X-API-Token' header;");
    println!("    the dashboard receives it injected automatically)");
    println!("📡 Server running at http://127.0.0.1:9876");
    println!("🖥️  Web Dashboard: http://127.0.0.1:9876/dashboard");
    println!("💻 Shell API: POST /api/shell/execute (body: {{\"command\": \"ls -la\"}})");
    println!("🎬 YouTube Subtitle APIs:");
    println!("   GET  /api/youtube/search?q=<query>          - search YouTube (15 results)");
    println!("   GET  /api/youtube/list?url=<url>            - list available subtitles");
    println!("   POST /api/youtube/download                   - download subtitles (body: {{\"url\": \"...\", \"lang\": \"en\", \"format\": \"srt\"}})");
    println!("   POST /api/youtube/schedule                   - schedule recurring subtitle download");
    println!("   GET  /api/youtube/schedules                  - list all scheduled tasks");
    println!("   PUT  /api/youtube/schedule/<task_id>?enabled=true");
    println!("   POST /api/youtube/execute/<task_id>          - run a scheduled task now (requires X-API-Token)");
    println!("📅 Scheduled tasks checked every 5 minutes");
    println!();

    // Refresh rate: loaded from config/heartbeat.json (fallback 600ms) and
    // adjustable at runtime via POST /api/heartbeat/interval.
    let hb_interval_ms = web::Data::new(HbInterval(AtomicU64::new(load_hb_interval())));
    let hb_cycle = web::Data::new(HbCycle(AtomicU64::new(0)));

    let heartbeat = Heartbeat::new(hb_interval_ms.0.load(Ordering::Relaxed));

    // Action log (convención 2026-12-05, restaurada 2026-12-15): vive dentro
    // de Heartbeat y se comparte por Arc con el loop del scheduler (que
    // registra ejecuciones/fallos de tareas programadas) y con el endpoint
    // HTTP GET /api/heartbeat/log.
    let action_log = heartbeat.action_log_handle();

    println!(
        "Starting with cycle interval: {}ms (change it in the UI or POST /api/heartbeat/interval)",
        hb_interval_ms.0.load(Ordering::Relaxed)
    );

    let hb_stop = std::sync::Arc::new(AtomicBool::new(false));
    {
        let mut hb = heartbeat;
        let hb_interval_ms = hb_interval_ms.clone();
        let hb_cycle = hb_cycle.clone();
        let hb_stop = hb_stop.clone();
        // Heartbeat::tick() sleeps synchronously (std::thread::sleep): run the
        // loop on a dedicated blocking thread so a tokio worker is never stalled.
        // The loop watches hb_stop and exits within ~50ms of it being set:
        // without this, the runtime drop (after a graceful shutdown) waits
        // forever for this never-returning blocking task, leaving the process
        // alive and printing cycles after SIGTERM/SIGINT.
        task::spawn_blocking(move || {
            while !hb_stop.load(Ordering::Relaxed) {
                hb.tick();
                hb_cycle.0.store(hb.cycle_number(), Ordering::Relaxed);
                // Honor the configured refresh rate. tick() already sleeps 50ms
                // internally, so subtract that to keep the period honest.
                let ms = hb_interval_ms.0.load(Ordering::Relaxed).max(HB_MIN_INTERVAL_MS);
                let mut slept = 50u64;
                while slept < ms.saturating_sub(50) && !hb_stop.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    slept += 50;
                }
            }
        });
    }

    // Spawn the background subtitle scheduler
    tokio::spawn(schedule_scheduler_loop(action_log.clone()));

    // Generic task scheduler (new Tareas tab): deadline-driven loop with
    // ms-precision timers. The task API handlers poke `timer_waker` so new
    // or changed tasks are picked up immediately instead of waiting for
    // the next sleep (capped at 5 s anyway).
    let timer_waker = std::sync::Arc::new(tokio::sync::Notify::new());
    // SMTP store creado ANTES del scheduler: las tareas pueden notificar
    // por correo su resultado usando credenciales ya guardadas.
    let smtp_store = web::Data::new(std::sync::Mutex::new(smtp::SmtpStore::load(
        project_root().join("config").join("smtp_configs.json"),
    )));
    // Address book for task recipients (plain metadata, best-effort load).
    let contacts_store: ContactsData = web::Data::new(std::sync::Mutex::new(load_contacts()));
    // Recordatorios/cumpleanos: el mismo scheduler los evalúa y avisa por correo.
    let events_store: EventsData = web::Data::new(std::sync::Mutex::new(load_events()));
    tokio::spawn(task_scheduler_loop(action_log.clone(), timer_waker.clone(), smtp_store.clone(), events_store.clone()));

    // Audit point 9: create the rate limiter ONCE (outside the worker
    // closure) so all workers share the same counter via Arc.
    let rate_limiter = std::sync::Arc::new(RateLimiter::new(
        RATE_LIMIT_MAX_REQUESTS,
        RATE_LIMIT_WINDOW_SECS,
    ));

    // SMTP credential store: config metadata persisted secret-free in
    // config/smtp_configs.json (mode 0600); passwords persisted encrypted
    // in config/smtp_secrets.enc under config/smtp_master.key (0600).
    // Best-effort hardening: the config dir also holds api_token + master key.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            project_root().join("config"),
            std::fs::Permissions::from_mode(0o700),
        );
    }
    println!("📧 SMTP Mail API: POST /api/smtp/configs (verify & save), GET /api/smtp/configs, POST /api/smtp/send");
    println!("📇 Contactos API: GET/POST /api/contacts, DELETE /api/contacts/<email> (libreta para destinatarios de tareas)");
    println!("❤️ Heartbeat API: GET /api/heartbeat (status), POST /api/heartbeat/interval (change refresh rate), GET /api/heartbeat/log (action log)");
    println!("⏰ Generic tasks API: GET/POST /api/tasks, PUT/DELETE /api/tasks/<id>, POST /api/tasks/<id>/run (kinds: {})", tasks::TASK_KINDS.join(", "));

    let hb_interval_route = hb_interval_ms.clone();
    let hb_cycle_route = hb_cycle.clone();
    let action_log_route = web::Data::new(action_log);
    let server_result = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(api_token.clone()))
            .app_data(smtp_store.clone())
            .app_data(contacts_store.clone())
            .app_data(events_store.clone())
            .app_data(hb_interval_route.clone())
            .app_data(hb_cycle_route.clone())
            .app_data(action_log_route.clone())
            .app_data(web::Data::new(TimerWaker(timer_waker.clone())))
            .wrap(ApiAuth {
                token: api_token.clone(),
                limiter: rate_limiter.clone(),
            })
            // Shell API (existing)
            .route("/api/shell/execute", web::post().to(shell_execute))
            // Dashboard (existing)
            .route("/", web::get().to(dashboard))
            .route("/dashboard", web::get().to(dashboard))
            .route("/dashboard.html", web::get().to(dashboard))
            // Legacy: bookmarks/URLs old paths should not 404
            .route("/index.html", web::get().to(dashboard))
            // YouTube Subtitle APIs
            .route("/api/youtube/search", web::get().to(search_youtube))
            .route("/api/youtube/download", web::post().to(download_subtitles))
            .route("/api/youtube/list", web::get().to(list_subtitles))
            .route("/api/youtube/schedule", web::post().to(schedule_download))
            .route("/api/youtube/schedules", web::get().to(list_schedules))
            .route("/api/youtube/schedule/{task_id}", web::put().to(toggle_schedule))
            .route("/api/youtube/execute/{task_id}", web::post().to(execute_schedule))
            // YouTube MP3 APIs
            .route("/api/youtube/mp3/download", web::post().to(download_mp3))
            .route("/api/youtube/mp3/schedule", web::post().to(schedule_mp3_download))
            .route("/api/youtube/mp3/schedules", web::get().to(list_mp3_schedules))
            .route("/api/youtube/mp3/schedule/{task_id}", web::put().to(toggle_mp3_schedule))
            .route("/api/youtube/mp3/execute/{task_id}", web::post().to(execute_mp3_schedule))
            // yt-dlp self-update (venv-local, sin sudo)
            .route("/api/youtube/ytdlp/version", web::get().to(ytdlp_version_ep))
            .route("/api/youtube/ytdlp/update", web::post().to(ytdlp_update))
            // Cookies de YouTube (Netscape cookies.txt) — opcionales, anti-429.
            // POST con cuerpo plano (el fichero completo); límite ampliado
            // porque un export completo puede superar los 256 KB por defecto.
            .service(
                web::resource("/api/youtube/cookies")
                    .app_data(web::PayloadConfig::new(4 * 1024 * 1024))
                    .route(web::get().to(cookies_get))
                    .route(web::post().to(cookies_put))
                    .route(web::delete().to(cookies_delete)),
            )
            // Generic pipeline tasks (new Tareas tab — engine in src/tasks.rs)
            .route("/api/tasks", web::get().to(list_tasks))
            .route("/api/tasks", web::post().to(create_task))
            .route("/api/tasks/{task_id}", web::put().to(toggle_task))
            .route("/api/tasks/{task_id}", web::delete().to(delete_task))
            .route("/api/tasks/{task_id}/run", web::post().to(run_task_now))
            .route("/api/tasks/scripts", web::get().to(list_task_scripts))
            // SMTP outgoing-mail APIs (passwords encrypted at rest)
            .route("/api/smtp/configs", web::get().to(smtp_list))
            .route("/api/smtp/configs", web::post().to(smtp_add))
            .route("/api/smtp/configs/{config_id}", web::delete().to(smtp_delete))
            .route("/api/smtp/configs/{config_id}/password", web::post().to(smtp_set_password))
            .service(
                web::resource("/api/smtp/send")
                    // Attachments arrive base64-encoded: allow bigger bodies on this route only.
                    .app_data(web::JsonConfig::default().limit(30 * 1024 * 1024))
                    .route(web::post().to(smtp_send)),
            )
            // Address book (libreta de contactos) para destinatarios de tareas
            .route("/api/contacts", web::get().to(contacts_list))
            .route("/api/contacts", web::post().to(contacts_add))
            .route("/api/contacts/{email}", web::delete().to(contacts_delete))
            // Recordatorios y cumpleaños del calendario
            .route("/api/events", web::get().to(events_list))
            .route("/api/events", web::post().to(events_add))
            .route("/api/events/{event_id}", web::delete().to(events_delete))
            // Heartbeat refresh-rate control (used by the dashboard header)
            .route("/api/heartbeat", web::get().to(get_heartbeat_status))
            .route("/api/heartbeat/interval", web::post().to(set_heartbeat_interval))
            .route("/api/heartbeat/log", web::get().to(get_heartbeat_log))
    })
    .bind("127.0.0.1:9876")
    .map_err(|e| {
        // Friendly diagnostic: the usual cause is another instance still
        // holding the port (check `ps aux | grep heartbeat`).
        eprintln!("❌ could not bind 127.0.0.1:9876 — is another heartbeat instance running? ({})", e);
        e
    })?
    // Graceful stop on SIGINT/SIGTERM: without this the process only died
    // via SIGKILL in practice, and `pkill`/`stop-heartbeat` (SIGTERM) left
    // orphans counting cycles forever.
    .shutdown_signal(async {
        let ctrl_c = tokio::signal::ctrl_c();
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = ctrl_c => {}
                    _ = sigterm.recv() => {}
                }
            }
            Err(_) => {
                let _ = ctrl_c.await;
            }
        }
    })
    .run()
    .await;
    // Signal the blocking heartbeat loop to exit so the runtime can drop
    // cleanly right after the server shuts down (see spawn_blocking above).
    hb_stop.store(true, Ordering::Relaxed);
    server_result
}
