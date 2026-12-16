use std::time::{Duration, Instant};
use std::io;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

// Placeholder functions for future file I/O and data processing features.
// These are NOT deleted because:
// 1. read_from_file: Only reads external files; heartbeat manages its own in-memory state via Rust ownership.
//    Source files may be re-read multiple times.
// 2. write_to_log: Creates/appends to permanent log files. Logs are immutable once written (append-only).
//    No need to delete historical logs.
// 3. process_data: Transforms data without destroying sources. Buffers use Rust ownership/move semantics, no manual delete.

#[allow(dead_code)]
pub fn read_from_file(path: &str) -> Result<String, io::Error> {
    std::fs::read_to_string(path)
}

#[allow(dead_code)]
pub fn write_to_log(path: &str, content: &str) -> Result<(), io::Error> {
    use std::fs::OpenOptions;
    use std::io::Write;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{}", content)?;
    Ok(())
}

#[allow(dead_code)]
pub fn process_data(input: &[u8]) -> Vec<u8> {
    let mut out = input.to_vec();
    out.reverse();
    let sum: u8 = input.iter().sum();
    out.push(sum);
    out
}

/// Bounded action log (convención 2026-12-05, restaurada el 2026-12-15).
///
/// Only records actions the heartbeat actually performs: scheduled task
/// executions/failures detected by the periodic sweep. Ticks/sweeps with no
/// actions record NOTHING — the log never fills with "all OK" noise.
/// Capped at [`ACTION_LOG_CAP`] entries; the oldest are dropped when full.
/// Every entry is stamped with a UTC timestamp when recorded.
pub struct ActionLog {
    entries: VecDeque<String>,
    cap: usize,
}

/// Maximum number of entries kept in the action log (oldest dropped).
pub const ACTION_LOG_CAP: usize = 1000;

impl ActionLog {
    pub fn new() -> Self {
        ActionLog { entries: VecDeque::new(), cap: ACTION_LOG_CAP }
    }

    #[allow(dead_code)]
    pub fn with_cap(cap: usize) -> Self {
        ActionLog { entries: VecDeque::new(), cap: cap.max(1) }
    }

    /// Appends an entry stamped with the current UTC time. Drops the oldest
    /// entry first when the log is at capacity.
    pub fn record(&mut self, entry: impl Into<String>) {
        if self.entries.len() == self.cap {
            self.entries.pop_front();
        }
        self.entries.push_back(format!("{} {}", timestamp_utc(), entry.into()));
    }

    #[allow(dead_code)]
    pub fn entries(&self) -> Vec<String> { self.entries.iter().cloned().collect() }
    #[allow(dead_code)]
    pub fn len(&self) -> usize { self.entries.len() }
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool { self.entries.is_empty() }
    #[allow(dead_code)]
    pub fn cap(&self) -> usize { self.cap }
}

impl Default for ActionLog {
    fn default() -> Self {
        Self::new()
    }
}

/// UTC timestamp "YYYY-MM-DDTHH:MM:SSZ" for the given epoch seconds, using
/// the civil-calendar algorithm (no external deps). Pure function so tests
/// can pin known dates.
pub fn timestamp_from_epoch(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let (hh, mm, ss) = ((sod / 3600) % 24, (sod / 60) % 60, sod % 60);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;                                     // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);               // [0, 365]
    let mp = (5 * doy + 2) / 153;                                    // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1;                            // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 };                   // [1, 12]
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, m, d, hh, mm, ss)
}

/// Current UTC timestamp "YYYY-MM-DDTHH:MM:SSZ".
pub fn timestamp_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    timestamp_from_epoch(secs)
}

/// Heartbeat core struct with private fields (encapsulation).
/// All access is through the public interface only.
pub struct Heartbeat {
    cycle_number: u64,
    base_interval_ms: Duration,
    last_tick: Option<Instant>,
    /// Convención 2026-12-05 (restaurada 2026-12-15): log de acciones
    /// compartido (Arc<Mutex<..>>) con el scheduler y la API HTTP.
    action_log: Arc<Mutex<ActionLog>>,
}

impl Heartbeat {
    /// Initializes a Heartbeat with the given base interval in milliseconds (default 600ms).
    pub fn new(base_interval_ms: u64) -> Self {
        Heartbeat {
            cycle_number: 0,
            base_interval_ms: Duration::from_millis(base_interval_ms),
            last_tick: None,
            action_log: Arc::new(Mutex::new(ActionLog::new())),
        }
    }

    /// Executes one cycle: sleeps for the base interval and prints the cycle number
    /// along with the real elapsed time between cycles (in ms).
    pub fn tick(&mut self) {
        let now = Instant::now();
        let elapsed_ms = if let Some(last) = self.last_tick {
            let d = now.duration_since(last);
            d.as_millis() as u64
        } else {
            0u64
        };

        self.cycle_number += 1;
        self.last_tick = Some(now);

        // Brief sleep to simulate heartbeat rhythm
        std::thread::sleep(Duration::from_millis(50));

        println!("Cycle {} ({}ms between cycles)", self.cycle_number, elapsed_ms);
    }

    /// Returns the real last interval in ms between ticks (for tests).
    #[allow(dead_code)]
    pub fn get_last_interval_ms(&self) -> u64 {
        if let Some(last) = self.last_tick {
            Instant::now().duration_since(last).as_millis() as u64
        } else {
            0u64
        }
    }

    // Public getters/setters for fields that tests need to access.
    // Fields remain private — only exposed via these controlled methods.

    /// Get current cycle number.
    pub fn cycle_number(&self) -> u64 {
        self.cycle_number
    }

    /// Get base interval duration in milliseconds.
    pub fn base_interval_ms(&self) -> u64 {
        self.base_interval_ms.as_millis() as u64
    }

    /// Set the base interval to a new value (used by console 'start' command).
    #[allow(dead_code)]
    pub fn set_base_interval_ms(&mut self, ms: u64) {
        self.base_interval_ms = Duration::from_millis(ms);
    }

    /// Registra una acción en el log compartido (con timestamp UTC).
    ///
    /// Convención 2026-12-05 (restaurada 2026-12-15): solo se registran
    /// acciones reales — los ticks/sweeps sin acciones no registran nada.
    /// Tolerante a mutex envenenado: un fallo de logging no debe tumbar
    /// nunca al llamador.
    pub fn record_action(&self, entry: impl Into<String>) {
        if let Ok(mut log) = self.action_log.lock() {
            log.record(entry);
        }
    }

    /// Handle compartido del log de acciones, para el loop del scheduler y
    /// el endpoint GET /api/heartbeat/log (mutabilidad interior vía Mutex).
    pub fn action_log_handle(&self) -> Arc<Mutex<ActionLog>> {
        self.action_log.clone()
    }
}

/// ConsoleCommand enum for parsing user input.
pub enum ConsoleCommand {
    Start(u64),
    Stop,
    Status,
}

/// Parse console input string into a ConsoleCommand.
/// Returns None if the command is not recognized.
pub fn parse_console_input(input: &str) -> Option<ConsoleCommand> {
    let parts: Vec<&str> = input.split_whitespace().collect();
    if parts.is_empty() {
        return None;
    }

    match parts[0].to_lowercase().as_str() {
        "start" => {
            if parts.len() < 2 {
                return None;
            }
            if let Ok(ms) = parts[1].parse::<u64>() {
                return Some(ConsoleCommand::Start(ms));
            }
            None
        }
        "stop" => Some(ConsoleCommand::Stop),
        "status" => Some(ConsoleCommand::Status),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_without_actions_log_nothing() {
        // Convención: los ticks sin acciones no registran nada.
        let mut hb = Heartbeat::new(600);
        hb.tick();
        hb.tick();
        assert!(hb.action_log_handle().lock().unwrap().is_empty());
    }

    #[test]
    fn record_action_appends_with_timestamp() {
        let hb = Heartbeat::new(600);
        hb.record_action("scheduled subtitle task abc executed: ok");
        let entries = hb.action_log_handle().lock().unwrap().entries();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].ends_with("scheduled subtitle task abc executed: ok"));
        // El prefijo es un timestamp UTC "YYYY-MM-DDTHH:MM:SSZ" (20 chars).
        assert_eq!(&entries[0][10..11], "T");
        assert_eq!(&entries[0][19..20], "Z");
    }

    #[test]
    fn action_log_is_capped_at_1000() {
        let mut log = ActionLog::new();
        for i in 0..1005 {
            log.record(format!("entry-{}", i));
        }
        assert_eq!(log.len(), 1000);
        let entries = log.entries();
        assert!(entries[0].contains("entry-5"), "the 5 oldest entries should be dropped");
        assert!(entries[999].contains("entry-1004"));
    }

    #[test]
    fn timestamp_from_epoch_known_dates() {
        assert_eq!(timestamp_from_epoch(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp_from_epoch(1797292800), "2026-12-15T00:00:00Z");
        assert_eq!(timestamp_from_epoch(1709208000), "2024-02-29T12:00:00Z");
        assert_eq!(timestamp_from_epoch(951868799), "2000-02-29T23:59:59Z");
    }
}
