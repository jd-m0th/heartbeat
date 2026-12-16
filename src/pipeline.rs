use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

/// Configuration for a YouTube subtitle download task
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleTask {
    pub task_id: String,
    pub video_url: String,
    pub video_id: String,
    pub prefer_lang: String,
    pub skip_auto: bool,
    pub format: String,
    pub output_dir: String,
    pub interval_minutes: u64,
    pub enabled: bool,
    pub last_run: Option<String>,
    pub next_run: Option<String>,
    pub config_path: String,
}

/// Result from a subtitle download operation
/// `serde(default)`: the Python pipeline may return partial JSON on errors
/// (e.g. only {success, error}); missing fields must not turn a real error
/// message into a generic "Failed to parse result".
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadResult {
    pub success: bool,
    pub video_id: Option<String>,
    pub title: Option<String>,
    pub subtitle_path: Option<String>,
    pub language: String,
    pub format: String,
    pub size_kb: Option<f64>,
    pub error: Option<String>,
}

/// Result from listing available subtitles
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SubtitleInfo {
    pub success: bool,
    pub video_id: Option<String>,
    pub title: Option<String>,
    pub available_subtitles: HashMap<String, Vec<String>>,
    pub auto_generated_captions: HashMap<String, Vec<String>>,
}

/// Scheduled task list response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskList {
    pub tasks: Vec<ScheduleTask>,
    pub total: usize,
}

/// Configuration for an MP3 download task
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mp3ScheduleTask {
    pub task_id: String,
    pub video_url: String,
    pub video_id: String,
    pub audio_format: String,
    pub quality: String,
    pub output_dir: String,
    pub interval_minutes: u64,
    pub enabled: bool,
    pub last_run: Option<String>,
    pub next_run: Option<String>,
    pub config_path: String,
}

/// Result from an MP3 download operation
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Mp3DownloadResult {
    pub success: bool,
    pub video_id: Option<String>,
    pub title: Option<String>,
    pub audio_format: String,
    pub quality: String,
    pub output_path: Option<String>,
    pub file_size_mb: Option<f64>,
    pub error: Option<String>,
}

/// Result from listing available audio formats
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Mp3InfoResult {
    pub success: bool,
    pub video_id: Option<String>,
    pub title: Option<String>,
    pub duration: Option<u64>,
    pub available_formats: Vec<String>,
    pub error: Option<String>,
}

/// Scheduled MP3 task list response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mp3TaskList {
    pub tasks: Vec<Mp3ScheduleTask>,
    pub total: usize,
}

/// Validate a YouTube video id: exactly 11 chars from [A-Za-z0-9_-].
/// Defense-in-depth against path traversal in config file paths
/// (the HTTP layer also validates, but the pipeline must not trust callers).
/// Audit point 5 (defense in depth): re-validate yt-dlp inputs at the
/// pipeline layer so unsafe values never reach the embedded Python scripts.
fn valid_yt_inputs(audio_format: &str, quality: &str) -> Result<(), String> {
    const FORMATS: [&str; 9] = ["mp3", "m4a", "aac", "opus", "flac", "wav", "webm", "mkv", "ogg"];
    let q_ok = quality == "best"
        || (!quality.is_empty() && quality.len() <= 4 && quality.chars().all(|c| c.is_ascii_digit()));
    if !FORMATS.contains(&audio_format.to_ascii_lowercase().as_str()) || !q_ok {
        return Err("Invalid audio_format or quality".to_string());
    }
    Ok(())
}

/// Audit point 6: a task is due when next_run is missing/unparseable or
/// when the stored unix timestamp (seconds) has been reached.
pub fn task_due(next_run: &Option<String>, now_secs: u64) -> bool {
    match next_run {
        None => true,
        Some(s) => match s.trim().parse::<u64>() {
            Ok(ts) => now_secs >= ts,
            Err(_) => true, // malformed timestamp: do not block the task forever
        },
    }
}

fn valid_video_id(id: &str) -> bool {
    id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// YouTube pipeline manager
#[derive(Debug)]
pub struct YoutubePipelineManager {
    pub config_dir: String,
    pub schedule_dir: String,
}

impl YoutubePipelineManager {
    /// Create a new pipeline manager with default directories
    pub fn new() -> Self {
        YoutubePipelineManager {
            config_dir: crate::project_root().join("config").to_string_lossy().to_string(),
            schedule_dir: crate::project_root().join("pipeline").join("logs").join("youtube").to_string_lossy().to_string(),
        }
    }

    /// Ensure required directories exist
    fn ensure_dirs(&self) -> io::Result<()> {
        fs::create_dir_all(&self.config_dir)?;
        fs::create_dir_all(&self.schedule_dir)?;
        Ok(())
    }

    /// Download subtitles for a YouTube video
    pub fn download_subtitles(&self, url: &str, prefer_lang: &str, format: &str) -> DownloadResult {
        let script = r#"
import sys
import os as _os
sys.path.insert(0, _os.path.join(_os.environ.get('HEARTBEAT_PROJECT_ROOT', '/home/josedz/heartbeat'), 'pipeline'))
from youtube_subtitle_downloader import download_subtitles
import json

_kwargs = dict(
    video_url=sys.argv[1],
    prefer_lang=sys.argv[2] if len(sys.argv) > 2 else 'en',
    format=sys.argv[3] if len(sys.argv) > 3 else 'srt',
)
if len(sys.argv) > 4 and sys.argv[4]:
    _kwargs['output_dir'] = sys.argv[4]
result = download_subtitles(**_kwargs)
print(json.dumps(result))
"#;

        // All downloads live inside the project tree (~/heartbeat/downloads/…)
        let sub_out_dir = crate::project_root()
            .join("downloads").join("subtitles").to_string_lossy().to_string();
        match self.run_python_script(script, &[url, prefer_lang, format, &sub_out_dir]) {
            Ok(output) => {
                match Self::parse_pipeline_json::<DownloadResult>(&output) {
                    Some(result) => result,
                    None => {
                        // Diagnostic: surface the raw stdout shape (like the mp3 path)
                        let head: String = output.chars().take(200).collect();
                        eprintln!("[pipeline] subs-parse-fail head={:?}", head);
                        DownloadResult {
                        success: false,
                        video_id: None,
                        title: None,
                        subtitle_path: None,
                        language: prefer_lang.to_string(),
                        format: format.to_string(),
                        size_kb: None,
                        error: Some("Failed to parse result".to_string()),
                    }
                }
                }
            }
            Err(_) => DownloadResult {
                success: false,
                video_id: None,
                title: None,
                subtitle_path: None,
                language: prefer_lang.to_string(),
                format: format.to_string(),
                size_kb: None,
                error: Some("Execution error".to_string()),
            },
        }
    }

    /// List available subtitles for a video
    pub fn list_subtitles(&self, url: &str) -> SubtitleInfo {
        let script = r#"
import sys
import os as _os
sys.path.insert(0, _os.path.join(_os.environ.get('HEARTBEAT_PROJECT_ROOT', '/home/josedz/heartbeat'), 'pipeline'))
from youtube_subtitle_downloader import list_available_subtitles
import json

result = list_available_subtitles(sys.argv[1])
print(json.dumps(result))
"#;

        match self.run_python_script(script, &[url]) {
            Ok(output) => {
                match Self::parse_pipeline_json::<SubtitleInfo>(&output) {
                    Some(info) => info,
                    None => SubtitleInfo {
                        success: false,
                        video_id: None,
                        title: None,
                        available_subtitles: HashMap::new(),
                        auto_generated_captions: HashMap::new(),
                    },
                }
            }
            Err(_) => SubtitleInfo {
                success: false,
                video_id: None,
                title: None,
                available_subtitles: HashMap::new(),
                auto_generated_captions: HashMap::new(),
            },
        }
    }

    /// Create a scheduled download task
    pub fn create_schedule(&self, url: &str, prefer_lang: &str, interval_minutes: u64) -> Result<ScheduleTask, String> {
        self.ensure_dirs().map_err(|_| "Failed to create directories".to_string())?;

        let video_id = self.extract_video_id(url).map_err(|e| format!("Invalid URL: {}", e))?;
        let task_id = format!("subtitle_{}", video_id);
        let config_path = format!("{}/schedule_{}.json", self.config_dir, video_id);

        let task = ScheduleTask {
            task_id: task_id.clone(),
            video_url: url.to_string(),
            video_id: video_id.clone(),
            prefer_lang: prefer_lang.to_string(),
            skip_auto: true,
            format: "srt".to_string(),
            output_dir: crate::project_root().join("downloads").join("subtitles").to_string_lossy().to_string(),
            interval_minutes,
            enabled: true,
            last_run: None,
            next_run: None,
            config_path: config_path.clone(),
        };

        // Save task config to JSON file
        let config_json = serde_json::to_string_pretty(&task)
            .map_err(|_| "Failed to serialize task".to_string())?;

        fs::write(&config_path, &config_json)
            .map_err(|_| "Failed to write config".to_string())?;

        Ok(task)
    }

    /// List all scheduled tasks
    pub fn list_schedules(&self) -> TaskList {
        let mut tasks = Vec::new();
        
        if !Path::new(&self.config_dir).exists() {
            return TaskList { tasks, total: 0 };
        }

        for entry in fs::read_dir(&self.config_dir).ok().into_iter().flatten() {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("json") 
               && path.file_stem().and_then(|s| s.to_str())
                  .map(|s| s.starts_with("schedule_"))
               .unwrap_or(false) {
                
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(task) = serde_json::from_str::<ScheduleTask>(&content) {
                        tasks.push(task);
                    }
                }
            }
        }

        let total = tasks.len();
        TaskList { tasks, total }
    }

    /// Enable/disable a scheduled task
    pub fn toggle_task(&self, task_id: &str, enabled: bool) -> Result<ScheduleTask, String> {
        let clean_id = task_id.strip_prefix("subtitle_").unwrap_or(task_id);
        if !valid_video_id(clean_id) {
            return Err("Invalid task id".to_string());
        }
        let config_path = format!("{}/schedule_{}.json", self.config_dir, clean_id);
        
        let content = fs::read_to_string(&config_path)
            .map_err(|_| "Task not found".to_string())?;

        // Parse as Value to modify the enabled field
        let mut value: serde_json::Value = serde_json::from_str(&content)
            .map_err(|_| "Invalid task config".to_string())?;

        if let Some(obj) = value.as_object_mut() {
            obj.insert("enabled".to_string(), serde_json::Value::Bool(enabled));
        }

        let updated = serde_json::to_string_pretty(&value)
            .map_err(|_| "Failed to serialize task".to_string())?;

        fs::write(&config_path, &updated)
            .map_err(|_| "Failed to write config".to_string())?;

        // Return updated task
        serde_json::from_str(&updated)
            .map_err(|_| "Failed to deserialize task".to_string())
    }

    /// Execute a scheduled task immediately
    pub fn execute_task(&self, task_id: &str) -> Result<DownloadResult, String> {
        let clean_id = task_id.strip_prefix("subtitle_").unwrap_or(task_id);
        if !valid_video_id(clean_id) {
            return Err("Invalid task id".to_string());
        }
        let config_path = format!("{}/schedule_{}.json", self.config_dir, clean_id);
        
        let content = fs::read_to_string(&config_path)
            .map_err(|_| "Task not found".to_string())?;

        let task: ScheduleTask = serde_json::from_str(&content)
            .map_err(|_| "Invalid task config".to_string())?;

        if !task.enabled {
            return Err("Task is disabled".to_string());
        }

        Ok(self.download_subtitles(
            &task.video_url,
            &task.prefer_lang,
            &task.format,
        ))
    }

    /// Audit point 6: record that a scheduled task ran, updating
    /// last_run/next_run (unix epoch seconds as strings) so the scheduler
    /// honours `interval_minutes`. Always updated on attempt (success or
    /// failure) to avoid tight retry loops.
    pub fn mark_task_run(&self, task_id: &str, mp3: bool) -> Result<(), String> {
        let (prefix, stem) = if mp3 { ("mp3_", "mp3_schedule_") } else { ("subtitle_", "schedule_") };
        let clean_id = task_id.strip_prefix(prefix).unwrap_or(task_id);
        if !valid_video_id(clean_id) {
            return Err("Invalid task id".to_string());
        }
        let config_path = format!("{}/{}{}.json", self.config_dir, stem, clean_id);

        let content = fs::read_to_string(&config_path)
            .map_err(|_| "Task not found".to_string())?;
        let mut value: serde_json::Value = serde_json::from_str(&content)
            .map_err(|_| "Invalid task config".to_string())?;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let interval = value.get("interval_minutes").and_then(|v| v.as_u64()).unwrap_or(0);

        if let Some(obj) = value.as_object_mut() {
            obj.insert("last_run".to_string(), serde_json::Value::String(now.to_string()));
            obj.insert(
                "next_run".to_string(),
                serde_json::Value::String((now + interval.saturating_mul(60)).to_string()),
            );
        }

        let updated = serde_json::to_string_pretty(&value)
            .map_err(|_| "Failed to serialize task".to_string())?;
        fs::write(&config_path, updated)
            .map_err(|_| "Failed to write config".to_string())?;
        Ok(())
    }

    /// Download MP3/audio from a YouTube video
    pub fn download_mp3(&self, url: &str, audio_format: &str, quality: &str) -> Mp3DownloadResult {
        // Audit point 5: guard before building the embedded Python script.
        if let Err(e) = valid_yt_inputs(audio_format, quality) {
            return Mp3DownloadResult {
                success: false,
                video_id: None,
                title: None,
                audio_format: audio_format.to_string(),
                quality: quality.to_string(),
                output_path: None,
                file_size_mb: None,
                error: Some(e),
            };
        }
        let script = r#"
import sys
import os
from pathlib import Path  # used below; was imported too late (NameError)
import json, os

url = sys.argv[1]
audio_format = sys.argv[2] if len(sys.argv) > 2 else 'mp3'
quality = sys.argv[3] if len(sys.argv) > 3 else 'best'
output_dir = sys.argv[4] if len(sys.argv) > 4 else os.path.join(os.path.expanduser('~'), 'heartbeat', 'downloads', 'mp3')

try:
    video_id = None
    Path(output_dir).mkdir(parents=True, exist_ok=True)

    from yt_dlp import YoutubeDL
    
    ydl_opts = {
        'format': 'bestaudio/best',
        # Keep stdout clean: progress (\r-separated) pollutes the JSON result
        # line the Rust side parses ("Failed to parse result").
        'quiet': True,
        'no_warnings': True,
        'noprogress': True,
        'extract_flat': False,
        # Nombre basado en el TÍTULO (truncado a 150B por seguridad);
        # antes se usaba '%(id)s' y salía el código del vídeo.
        'outtmpl': os.path.join(output_dir, '%(title).150B.%(ext)s'),
        'noplaylist': True,
        'postprocessors': [{
            'key': 'FFmpegExtractAudio',
            'preferredcodec': audio_format,
            'preferredquality': '0' if quality == 'best' else (''.join(c for c in str(quality) if c.isdigit()) or '0'),
        }],
    }
    
    # Cookies opcionales (config/cookies.txt o $HEARTBEAT_YTDLP_COOKIEFILE):
    # ayudan a YouTube a no tratar el tráfico como anónimo → menos 429/bot-checks.
    _cf = os.environ.get('HEARTBEAT_YTDLP_COOKIEFILE') or (os.environ.get('HEARTBEAT_PROJECT_ROOT', '') + '/config/cookies.txt')
    if _cf and os.path.isfile(_cf):
        ydl_opts['cookiefile'] = _cf

    with YoutubeDL(ydl_opts) as ydl:
        info = ydl.extract_info(url, download=True)
        video_id = info.get('id') or 'unknown'
        # Ruta base ya sanitizada según outtmpl (nombre por título)
        base, _ = os.path.splitext(ydl.prepare_filename(info))
        
        result = {
            'success': True,
            'video_id': video_id,
            'title': info.get('title', ''),
            'audio_format': audio_format,
            'quality': quality,
            'output_path': None,
            'file_size_mb': None,
            'error': None,
        }
        
        # Find the output file (nuevo: por título; fallback: ficheros legacy por id)
        candidates = []
        for ext in [audio_format, 'm4a', 'webm', 'mkv', 'mp4']:
            candidates.append(base + '.' + ext)
            candidates.append(os.path.join(output_dir, f'{video_id}.{ext}'))
        for filepath in candidates:
            if os.path.exists(filepath):
                size_mb = os.path.getsize(filepath) / (1024 * 1024)
                result['output_path'] = filepath
                result['file_size_mb'] = round(size_mb, 2)
                break
        
    print(json.dumps(result))
except Exception as e:
    result = {
        'success': False,
        'video_id': None,
        'title': None,
        'audio_format': audio_format,
        'quality': quality,
        'output_path': None,
        'file_size_mb': None,
        'error': str(e),
    }
    print(json.dumps(result))
"#;

        // Audit point 10: MP3 output directory configurable via env var.
        // Default: <project_root>/downloads/mp3 (everything lives in ~/heartbeat).
        let mp3_out_dir = std::env::var("HEARTBEAT_MP3_DOWNLOADS")
            .unwrap_or_else(|_| crate::project_root().join("downloads").join("mp3").to_string_lossy().to_string());
        match self.run_python_script(script, &[url, audio_format, quality, &mp3_out_dir]) {
            Ok(output) => {
                match Self::parse_pipeline_json::<Mp3DownloadResult>(&output) {
                    Some(result) => result,
                    None => {
                        // Diagnostic: surface the raw stdout shape when a
                        // pipeline script's result cannot be parsed (the API
                        // client only sees a generic error otherwise).
                        let head: String = output.chars().take(160).collect();
                        let tail: String = output.chars().rev().take(160).collect();
                        eprintln!("[pipeline] mp3-parse-fail head={:?}", head);
                        eprintln!("[pipeline] mp3-parse-fail tail(rev)={:?}", tail);
                        Mp3DownloadResult {
                            success: false,
                            video_id: None,
                            title: None,
                            audio_format: audio_format.to_string(),
                            quality: quality.to_string(),
                            output_path: None,
                            file_size_mb: None,
                            error: Some("Failed to parse result".to_string()),
                        }
                    }
                }
            }
            Err(_) => Mp3DownloadResult {
                success: false,
                video_id: None,
                title: None,
                audio_format: audio_format.to_string(),
                quality: quality.to_string(),
                output_path: None,
                file_size_mb: None,
                error: Some("Execution error".to_string()),
            },
        }
    }

    /// List available audio info for a YouTube video
    pub fn list_mp3_info(&self, url: &str) -> Mp3InfoResult {
        let script = r#"
import sys
import os
import re
from yt_dlp import YoutubeDL
import json

url = sys.argv[1]

def get_video_id(url):
    # Local implementation (was imported from the goose project; everything
    # must live inside ~/heartbeat).
    pats = (r'(?:youtube\.com/watch\?v=)([a-zA-Z0-9_-]{11})',
            r'(?:youtu\.be/)([a-zA-Z0-9_-]{11})',
            r'(?:youtube\.com/(?:shorts|embed|v)/)([a-zA-Z0-9_-]{11})')
    for pat in pats:
        m = re.search(pat, url)
        if m:
            return m.group(1)
    if len(url) == 11 and re.fullmatch(r'[a-zA-Z0-9_-]{11}', url):
        return url
    raise ValueError('Could not extract video ID from: ' + url)

try:
    video_id = get_video_id(url)
    
    _opts = {'quiet': True, 'no_warnings': True}
    _cf = os.environ.get('HEARTBEAT_YTDLP_COOKIEFILE') or (os.environ.get('HEARTBEAT_PROJECT_ROOT', '') + '/config/cookies.txt')
    if _cf and os.path.isfile(_cf):
        _opts['cookiefile'] = _cf
    with YoutubeDL(_opts) as ydl:
        info = ydl.extract_info(url, download=False)
        # 'formats' lives on the extracted info dict; `ydl.formats` does not
        # exist in modern yt-dlp releases (AttributeError → generic failure).
        formats = info.get('formats', [])
        audio_exts = set()
        for f in formats:
            acodec = f.get('acodec', 'none')
            if acodec != 'none' and acodec != 'unknown' and acodec != '':
                ext = f.get('ext', '')
                if ext:
                    audio_exts.add(ext)
        
        result = {
            'success': True,
            'video_id': video_id,
            'title': info.get('title', ''),
            'duration': info.get('duration'),
            'available_formats': sorted(list(audio_exts)),
            'error': None,
        }
    print(json.dumps(result))
except Exception as e:
    result = {
        'success': False,
        'video_id': None,
        'title': None,
        'duration': None,
        'available_formats': [],
        'error': str(e),
    }
    print(json.dumps(result))
"#;

        match self.run_python_script(script, &[url]) {
            Ok(output) => {
                match Self::parse_pipeline_json::<Mp3InfoResult>(&output) {
                    Some(info) => info,
                    None => Mp3InfoResult {
                        success: false,
                        video_id: None,
                        title: None,
                        duration: None,
                        available_formats: Vec::new(),
                        error: Some("Failed to parse MP3 info result".to_string()),
                    },
                }
            }
            Err(_) => Mp3InfoResult {
                success: false,
                video_id: None,
                title: None,
                duration: None,
                available_formats: Vec::new(),
                error: Some("Failed to execute yt-dlp metadata query".to_string()),
            },
        }
    }

    /// Create a scheduled MP3 download task
    pub fn create_mp3_schedule(&self, url: &str, audio_format: &str, quality: &str, interval_minutes: u64) -> Result<Mp3ScheduleTask, String> {
        // Audit point 5: same whitelist at schedule-creation time.
        valid_yt_inputs(audio_format, quality)?;
        self.ensure_dirs().map_err(|_| "Failed to create directories".to_string())?;

        let video_id = self.extract_video_id(url).map_err(|e| format!("Invalid URL: {}", e))?;
        let task_id = format!("mp3_{}", video_id);
        let config_path = format!("{}/mp3_schedule_{}.json", self.config_dir, video_id);

        let task = Mp3ScheduleTask {
            task_id: task_id.clone(),
            video_url: url.to_string(),
            video_id: video_id.clone(),
            audio_format: audio_format.to_string(),
            quality: quality.to_string(),
            output_dir: std::env::var("HEARTBEAT_MP3_DOWNLOADS").unwrap_or_else(|_| crate::project_root().join("downloads").join("mp3").to_string_lossy().to_string()),
            interval_minutes,
            enabled: true,
            last_run: None,
            next_run: None,
            config_path: config_path.clone(),
        };

        let config_json = serde_json::to_string_pretty(&task)
            .map_err(|_| "Failed to serialize task".to_string())?;

        fs::write(&config_path, &config_json)
            .map_err(|_| "Failed to write config".to_string())?;

        Ok(task)
    }

    /// List all scheduled MP3 tasks
    pub fn list_mp3_schedules(&self) -> Mp3TaskList {
        let mut tasks = Vec::new();
        
        if !Path::new(&self.config_dir).exists() {
            return Mp3TaskList { tasks, total: 0 };
        }

        for entry in fs::read_dir(&self.config_dir).ok().into_iter().flatten() {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("json") 
               && path.file_stem().and_then(|s| s.to_str())
                  .map(|s| s.starts_with("mp3_schedule_"))
               .unwrap_or(false) {
                
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(task) = serde_json::from_str::<Mp3ScheduleTask>(&content) {
                        tasks.push(task);
                    }
                }
            }
        }

        let total = tasks.len();
        Mp3TaskList { tasks, total }
    }

    /// Enable/disable a scheduled MP3 task
    pub fn toggle_mp3_task(&self, task_id: &str, enabled: bool) -> Result<Mp3ScheduleTask, String> {
        let clean_id = task_id.strip_prefix("mp3_").unwrap_or(task_id);
        if !valid_video_id(clean_id) {
            return Err("Invalid task id".to_string());
        }
        let config_path = format!("{}/mp3_schedule_{}.json", self.config_dir, clean_id);
        
        let content = fs::read_to_string(&config_path)
            .map_err(|_| "Task not found".to_string())?;

        let mut value: serde_json::Value = serde_json::from_str(&content)
            .map_err(|_| "Invalid task config".to_string())?;

        if let Some(obj) = value.as_object_mut() {
            obj.insert("enabled".to_string(), serde_json::Value::Bool(enabled));
        }

        let updated = serde_json::to_string_pretty(&value)
            .map_err(|_| "Failed to serialize task".to_string())?;

        fs::write(&config_path, &updated)
            .map_err(|_| "Failed to write config".to_string())?;

        serde_json::from_str(&updated)
            .map_err(|_| "Failed to deserialize task".to_string())
    }

    /// Execute a scheduled MP3 task immediately
    pub fn execute_mp3_task(&self, task_id: &str) -> Result<Mp3DownloadResult, String> {
        let clean_id = task_id.strip_prefix("mp3_").unwrap_or(task_id);
        if !valid_video_id(clean_id) {
            return Err("Invalid task id".to_string());
        }
        let config_path = format!("{}/mp3_schedule_{}.json", self.config_dir, clean_id);
        
        let content = fs::read_to_string(&config_path)
            .map_err(|_| "Task not found".to_string())?;

        let task: Mp3ScheduleTask = serde_json::from_str(&content)
            .map_err(|_| "Invalid task config".to_string())?;

        if !task.enabled {
            return Err("Task is disabled".to_string());
        }

        Ok(self.download_mp3(
            &task.video_url,
            &task.audio_format,
            &task.quality,
        ))
    }

    /// Parse the JSON result printed by an embedded Python script.
    ///
    /// yt-dlp progress (and prints from imported modules) can reach stdout
    /// even in quiet mode, so the script's trailing `print(json.dumps(...))`
    /// is located by scanning lines from the END and taking the first that
    /// parses as the target type. Falls back to parsing the whole output.
    fn parse_pipeline_json<T>(output: &str) -> Option<T>
    where
        T: serde::de::DeserializeOwned,
    {
        // yt-dlp separates progress updates with \r (not \n), so the JSON can
        // share a "line" with progress junk — scan each line (from the end)
        // for the first '{' and try to parse from there.
        for line in output.lines().rev() {
            let t = line.trim();
            if let Some(idx) = t.find('{') {
                if let Ok(v) = serde_json::from_str::<T>(&t[idx..]) {
                    return Some(v);
                }
            }
        }
        serde_json::from_str::<T>(output).ok()
    }

    /// Run a Python script with arguments
    /// Search YouTube via yt-dlp's flat extractor (no downloads).
    /// Returns up to `max` lightweight results: video_id, title, url,
    /// duration, uploader, view_count.
    pub fn youtube_search(&self, query: &str, max: u32) -> Result<Vec<serde_json::Value>, String> {
        let script = r#"
import sys, json, os
from yt_dlp import YoutubeDL
query = sys.argv[1]
limit = int(sys.argv[2])
opts = {
    'quiet': True, 'no_warnings': True, 'noprogress': True,
    'extract_flat': 'in_playlist',
    'playlist_items': '1-%d' % limit,
    'skip_download': True,
}
_cf = os.environ.get('HEARTBEAT_YTDLP_COOKIEFILE') or (os.environ.get('HEARTBEAT_PROJECT_ROOT', '') + '/config/cookies.txt')
if _cf and os.path.isfile(_cf):
    opts['cookiefile'] = _cf
with YoutubeDL(opts) as ydl:
    info = ydl.extract_info('ytsearch%d:' % limit + query, download=False)
out = []
for e in (info.get('entries') or []):
    if not e or not e.get('id'):
        continue
    vid = e['id']
    out.append({
        'video_id': vid,
        'title': e.get('title') or '',
        'url': 'https://www.youtube.com/watch?v=' + vid,
        'duration': e.get('duration'),
        'uploader': e.get('uploader') or e.get('channel') or '',
        'view_count': e.get('view_count'),
    })
print(json.dumps(out))
"#;
        let max_s = max.to_string();
        let output = self.run_python_script(script, &[query, &max_s])?;
        Self::parse_pipeline_json::<Vec<serde_json::Value>>(&output)
            .ok_or_else(|| "Search pipeline returned unparseable output".to_string())
    }

    fn run_python_script(&self, script: &str, args: &[&str]) -> Result<String, String> {
        let py = resolve_python();
        let mut cmd = Command::new(&py);
        cmd.env("HEARTBEAT_PROJECT_ROOT", crate::project_root());
        cmd.arg("-c").arg(script);
        
        for arg in args {
            cmd.arg(arg);
        }

        let output = cmd.output()
            .map_err(|_| "Command execution failed".to_string())?;

        if !output.status.success() {
            // Audit point 7: stderr can contain absolute paths and raw
            // interpreter errors. Log it server-side and return a generic
            // message to API clients.
            let stderr = String::from_utf8_lossy(&output.stderr);
            eprintln!("[pipeline] python3 failed ({}): {}", output.status, stderr.trim());
            return Err(format!("Python process failed with status {}", output.status));
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Extract video ID from URL
    fn extract_video_id(&self, url: &str) -> Result<String, String> {
        let patterns = [
            r"(?:youtube\.com\/watch\?v=)([a-zA-Z0-9_-]{11})",
            r"(?:youtube\.com\/shorts\/)([a-zA-Z0-9_-]{11})",
            r"(?:youtu\.be\/)([a-zA-Z0-9_-]{11})",
            r"(?:youtube\.com\/embed\/)([a-zA-Z0-9_-]{11})",
        ];

        for pattern in &patterns {
            let re = regex::Regex::new(pattern).unwrap();
            if let Some(caps) = re.captures(url) {
                return Ok(caps[1].to_string());
            }
        }

        if url.len() == 11 && url.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Ok(url.to_string());
        }

        Err("Could not extract video ID from URL".to_string())
    }
}

impl Default for YoutubePipelineManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Interpreter resolution shared by the embedded pipeline scripts and the
/// generic task runner (src/tasks.rs): $HEARTBEAT_PYTHON override →
/// project-local .venv/bin/python3 (holds yt-dlp + deps) → system python3.
/// The server's PATH often lacks yt_dlp (e.g. when the server itself
/// runs inside another venv), which made every pipeline call fail
/// with a generic "Could not fetch video info".
pub fn resolve_python() -> String {
    let env_py = std::env::var("HEARTBEAT_PYTHON").unwrap_or_default();
    if !env_py.is_empty() {
        return env_py;
    }
    let venv_py = crate::project_root().join(".venv").join("bin").join("python3");
    if venv_py.exists() {
        venv_py.to_string_lossy().into_owned()
    } else {
        "python3".to_string()
    }
}

#[cfg(test)]
mod tests_round2 {
    use super::*;

    #[test]
    fn task_due_respects_interval() {
        let now = 1_000_000u64;
        assert!(task_due(&None, now));                       // never run -> due
        assert!(task_due(&Some((now - 1).to_string()), now)); // past -> due
        assert!(!task_due(&Some((now + 3600).to_string()), now)); // future -> not due
        assert!(task_due(&Some("garbage".to_string()), now)); // malformed -> due
    }

    #[test]
    fn yt_input_validation_round2() {
        assert!(valid_yt_inputs("mp3", "best").is_ok());
        assert!(valid_yt_inputs("MP3", "128").is_ok());
        assert!(valid_yt_inputs("exe", "best").is_err());
        assert!(valid_yt_inputs("mp3", "9x").is_err());
        assert!(valid_yt_inputs("mp3", "").is_err());
    }
}
