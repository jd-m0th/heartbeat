//! Calendar events: reminders and birthdays stored in config/events.json.
//!
//! Pure module (no actix, no SMTP): validation + occurrence arithmetic so the
//! "when is this due?" logic is unit-testable. The scheduler in main.rs asks
//! [`due_event_indices`] which events have an un-notified occurrence and does
//! the mail plumbing; the dashboard renders them in the 📅 Calendario tab
//! alongside scheduled tasks.

use serde::{Deserialize, Serialize};

/// kind == "recordatorio": one-shot at run_at_ms (epoch, UTC).
/// kind == "cumpleanos": recurs every year on month/day; time_hhmm ("HH:MM",
/// local wall clock) is optional and only enables the email reminder — the
/// entry still shows on the calendar without a time.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CalendarEvent {
    pub id: String,
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub run_at_ms: Option<u64>,
    #[serde(default)]
    pub month: Option<u32>,
    #[serde(default)]
    pub day: Option<u32>,
    #[serde(default)]
    pub time_hhmm: Option<String>,
    #[serde(default)]
    pub notify_config_id: Option<String>,
    #[serde(default)]
    pub notify_to: Option<String>,
    pub created_at_ms: u64,
    /// Occurrence epoch already notified (crash/offline guard: never re-fire).
    #[serde(default)]
    pub last_notified_ms: Option<u64>,
}

pub const EVENTS_MAX: usize = 500;

pub fn new_id(now_ms: u64) -> String {
    let mut buf = [0u8; 4];
    if getrandom::fill(&mut buf).is_err() {
        buf = now_ms.to_le_bytes()[..4].try_into().unwrap(); // fallback determinista
    }
    format!("evt_{:x}_{:08x}", now_ms, u32::from_le_bytes(buf))
}

fn clean(s: &str, max: usize) -> Result<String, String> {
    let t: String = s
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    if t.is_empty() {
        return Err("campo vacío".to_string());
    }
    if t.chars().count() > max {
        return Err(format!("demasiado largo (máx {} caracteres)", max));
    }
    Ok(t)
}

pub fn valid_hhmm(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b[..2].iter().all(|c| c.is_ascii_digit())
        && b[3..].iter().all(|c| c.is_ascii_digit())
        && (b[0] - b'0') * 10 + (b[1] - b'0') <= 23
        && (b[3] - b'0') * 10 + (b[4] - b'0') <= 59
}

/// Days since 1970-01-01 (Howard Hinnant's civil algorithm, no deps).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Campos validados/normalizados de un evento (lo que devuelve `validate`).
type ValidatedFields = (String, String, String, Option<u64>, Option<u32>, Option<u32>, Option<String>);

/// Validate/normalize an incoming create request. `notify_pair` = both fields
/// set together; `cfg_exists` verifies the credential id (checked here so the
/// handler stays thin). Returns the validated fields.
#[allow(clippy::too_many_arguments)]
pub fn validate(
    kind: &str,
    title: &str,
    notes: &str,
    run_at_ms: Option<u64>,
    month: Option<u32>,
    day: Option<u32>,
    time_hhmm: Option<&str>,
    notify_config_id: Option<&str>,
    notify_to: Option<&str>,
    now_ms: u64,
    cfg_exists: impl Fn(&str) -> bool,
) -> Result<ValidatedFields, String> {
    let title = clean(title, 100)?;
    let notes = clean_opt(notes, 500)?;
    let (run_at_ms, month, day, time_hhmm) = match kind {
        "recordatorio" => {
            let r = run_at_ms.ok_or("recordatorio requiere run_at_ms (epoch ms)")?;
            if r <= now_ms {
                return Err("run_at_ms debe ser una fecha futura".to_string());
            }
            if time_hhmm.is_some() {
                return Err("recordatorio no admite time_hhmm (usa la fecha exacta en run_at_ms)".to_string());
            }
            (Some(r), None, None, None)
        }
        "cumpleanos" => {
            if run_at_ms.is_some() {
                return Err("cumpleanos no admite run_at_ms".to_string());
            }
            let (m, d) = (month.ok_or("cumpleanos requiere month")?, day.ok_or("cumpleanos requiere day")?);
            if !(1..=12).contains(&m) {
                return Err("month fuera de rango (1-12)".to_string());
            }
            if d == 0 || d > days_in_month(2024, m) {
                return Err("day inválido para el month".to_string());
            }
            let t = match time_hhmm {
                Some(t) if !t.is_empty() => {
                    if !valid_hhmm(t) {
                        return Err("time_hhmm debe ser HH:MM (00:00-23:59)".to_string());
                    }
                    Some(t.to_string())
                }
                _ => None,
            };
            (None, Some(m), Some(d), t)
        }
        other => return Err(format!("kind debe ser 'recordatorio' o 'cumpleanos' (recibido '{}')", other)),
    };
    match (notify_config_id, notify_to) {
        (Some(c), Some(t)) => {
            if clean(c, 64).is_err() {
                return Err("notify_config_id inválido".to_string());
            }
            if !cfg_exists(c) {
                return Err(format!("credencial SMTP '{}' no existe", c));
            }
            let recips = crate::smtp::validate_recipient_list(t)?;
            if recips.is_empty() {
                return Err("notify_to no contiene destinatarios válidos".to_string());
            }
        }
        (None, None) => {}
        _ => return Err("notify_config_id y notify_to se envían juntos o no se envían".to_string()),
    }
    Ok((kind.to_string(), title, notes, run_at_ms, month, day, time_hhmm))
}

fn clean_opt(s: &str, max: usize) -> Result<String, String> {
    if s.trim().is_empty() {
        return Ok(String::new());
    }
    clean(s, max)
}

/// Local UTC offset in seconds (e.g. -3600 for UTC+1), read once from the OS
/// via `date +%z`. Degrades to 0 (UTC) if the command is unavailable.
pub fn local_offset_secs() -> i64 {
    static OFF: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| {
        fn off() -> Option<i64> {
            let out = std::process::Command::new("date").arg("+%z").output().ok()?;
            let s = String::from_utf8(out.stdout).ok()?;
            let s = s.trim().to_string();
            if s.len() != 5 { return Some(0); }
            let sign = if s.starts_with('-') { -1i64 } else { 1 };
            let hh: i64 = s[1..3].parse().ok()?;
            let mm: i64 = s[3..5].parse().ok()?;
            Some(sign * (hh * 3600 + mm * 60))
        }
        off().unwrap_or(0)
    })
}

/// Birthday occurrence (epoch ms) for a given calendar year at time_hhmm
/// local wall clock; None when the birthday has no time (display only).
pub fn birthday_occurrence_ms(ev: &CalendarEvent, year: i64, offset_secs: i64) -> Option<u64> {
    let (m, d) = (ev.month?, ev.day?);
    if d == 0 || d > days_in_month(year, m) {
        return None; // e.g. Feb 29 in a non-leap year
    }
    let (hh, mm) = parse_hhmm(ev.time_hhmm.as_deref()?)?;
    let local_midnight = days_from_civil(year, m, d) * 86400 + (hh * 3600 + mm * 60);
    Some(((local_midnight - offset_secs) as u64) * 1000)
}

fn parse_hhmm(s: &str) -> Option<(i64, i64)> {
    if !valid_hhmm(s) {
        return None;
    }
    Some(((s[0..2].parse().unwrap_or(0)) as i64, (s[3..5].parse().unwrap_or(0)) as i64))
}

/// The un-notified occurrence of `ev` that is now due, if any.
/// recordatorio: fires once at run_at_ms (catch-up after downtime included).
/// cumpleanos: this year's occurrence once its time passed; a missed
/// occurrence is delivered late on the next tick, never duplicated
/// (last_notified_ms guard).
pub fn due_occurrence_ms(ev: &CalendarEvent, now_ms: u64, offset_secs: i64) -> Option<u64> {
    let notified = ev.last_notified_ms.unwrap_or(0);
    match ev.kind.as_str() {
        "recordatorio" => {
            let r = ev.run_at_ms?;
            if now_ms >= r && r > notified { Some(r) } else { None }
        }
        "cumpleanos" if ev.time_hhmm.is_some() => {
            let days = (now_ms / 1000) as i64 + offset_secs;
            let (y, _, _) = civil_from_days(days.div_euclid(86400));
            let occ = birthday_occurrence_ms(ev, y, offset_secs)?;
            if now_ms >= occ && occ > notified { Some(occ) } else { None }
        }
        _ => None,
    }
}

/// Indices of events with a due occurrence (caller sends mail + records).
pub fn due_event_indices(events: &[CalendarEvent], now_ms: u64, offset_secs: i64) -> Vec<usize> {
    events
        .iter()
        .enumerate()
        .filter(|(_, e)| due_occurrence_ms(e, now_ms, offset_secs).is_some())
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: &str) -> CalendarEvent {
        CalendarEvent {
            id: "evt_x".into(),
            kind: kind.into(),
            title: "t".into(),
            notes: String::new(),
            run_at_ms: None,
            month: None,
            day: None,
            time_hhmm: None,
            notify_config_id: None,
            notify_to: None,
            created_at_ms: 0,
            last_notified_ms: None,
        }
    }

    #[test]
    fn civil_roundtrip() {
        for (y, m, d) in [(1970, 1, 1), (2000, 2, 29), (2026, 12, 15), (1969, 7, 20)] {
            let z = days_from_civil(y, m, d);
            assert_eq!(civil_from_days(z), (y, m, d));
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }

    #[test]
    fn reminder_due_once() {
        let mut e = ev("recordatorio");
        e.run_at_ms = Some(5_000);
        assert_eq!(due_occurrence_ms(&e, 4_999, 0), None);
        assert_eq!(due_occurrence_ms(&e, 5_000, 0), Some(5_000));
        e.last_notified_ms = Some(5_000);
        assert_eq!(due_occurrence_ms(&e, 99_999, 0), None);
        e.last_notified_ms = None;
        assert_eq!(due_occurrence_ms(&e, 99_999, 0), Some(5_000)); // catch-up tras apagón
    }

    #[test]
    fn birthday_annual_occurrence_utc() {
        let mut e = ev("cumpleanos");
        e.month = Some(12);
        e.day = Some(25);
        e.time_hhmm = Some("10:30".into());
        // UTC+1 → 10:30 local = 09:30 UTC.
        let occ = birthday_occurrence_ms(&e, 2026, 3600).unwrap();
        assert_eq!(occ, days_from_civil(2026, 12, 25) as u64 * 86_400_000 + 9 * 3_600_000 + 30 * 60_000);
        assert_eq!(due_occurrence_ms(&e, occ - 1, 3600), None);
        assert_eq!(due_occurrence_ms(&e, occ, 3600), Some(occ));
        e.last_notified_ms = Some(occ);
        // El año que viene vuelve a dispararse (ocurrencia > notified).
        let next = birthday_occurrence_ms(&e, 2027, 3600).unwrap();
        assert_eq!(due_occurrence_ms(&e, next, 3600), Some(next));
        // Sin hora: solo calendario, nunca correo.
        e.time_hhmm = None;
        assert_eq!(due_occurrence_ms(&e, occ + 86_400_000, 3600), None);
    }

    #[test]
    fn leap_day_skips_non_leap_years() {
        let mut e = ev("cumpleanos");
        e.month = Some(2);
        e.day = Some(29);
        e.time_hhmm = Some("00:00".into());
        assert!(birthday_occurrence_ms(&e, 2027, 0).is_none()); // no bisiesto
        assert!(birthday_occurrence_ms(&e, 2028, 0).is_some());
    }

    #[test]
    fn hhmm_validation() {
        assert!(valid_hhmm("00:00") && valid_hhmm("23:59"));
        assert!(!valid_hhmm("24:00") && !valid_hhmm("12:60") && !valid_hhmm("9:00") && !valid_hhmm("1200"));
    }

    #[test]
    fn validate_kinds() {
        let exists = |_c: &str| true;
        // recordatorio: falta fecha
        assert!(validate("recordatorio", "T", "", None, None, None, None, None, None, 1_000, exists).is_err());
        // fecha pasada
        assert!(validate("recordatorio", "T", "", Some(500), None, None, None, None, None, 1_000, exists).is_err());
        // ok
        let ok = validate("recordatorio", "T", "", Some(2_000), None, None, None, None, None, 1_000, exists);
        assert!(ok.is_ok());
        // cumpleanos con credencial inexistente
        assert!(validate("cumpleanos", "T", "", None, Some(1), Some(1), None, Some("nope"), Some("a@b.c"), 1_000, |_c| false).is_err());
        // kind inválido
        assert!(validate("otro", "T", "", None, None, None, None, None, None, 1_000, exists).is_err());
        // día 31 en abril
        assert!(validate("cumpleanos", "T", "", None, Some(4), Some(31), None, None, None, 1_000, exists).is_err());
    }
}
