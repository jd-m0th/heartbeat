use heartbeat::{Heartbeat, ConsoleCommand, parse_console_input};
use std::time::Instant;

/// Helper to get a timestamped string with timezone info.
fn timestamped() -> String {
    let _now = Instant::now();
    // Use the system time module for real timestamps
    use std::process::Command;
    let output = Command::new("date")
        .arg("+%Y-%m-%d %H:%M:%S %Z")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_else(|| "unknown".to_string());
    output.trim().to_string()
}

/// Helper to write a test log to the logs directory.
fn write_test_log(test_name: &str, passed: bool, details: &str) {
    let ts = timestamped();
    let status = if passed { "[PASSED]" } else { "[FAILED]" };
    let log_path = format!("/home/josedz/heartbeat/logs/test_{}.log", test_name);
    
    let content = format!(
        "=== Test: {} ===\n{}\n{}\nTimestamp: {}\n",
        test_name, status, details, ts
    );

    use std::fs::OpenOptions;
    use std::io::Write;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .expect("Failed to open log file");
    writeln!(file, "{}", content).expect("Failed to write to log file");
    
    // Also print to stdout for visibility
    println!("{}", content);
}

#[test]
fn test_initialization() {
    let hb = Heartbeat::new(600);
    
    let cycle = hb.cycle_number();
    let interval_ms = hb.base_interval_ms();
    
    assert_eq!(cycle, 0, "Initial cycle number should be 0");
    assert_eq!(interval_ms, 600, "Initial base interval should be 600ms");
    
    let details = format!(
        "cycle_number={} (expected 0), base_interval={}ms (expected 600ms)",
        cycle, interval_ms
    );
    
    write_test_log("initialization", true, &details);
}

#[test]
fn test_tick_interval() {
    let mut hb = Heartbeat::new(600);
    
    let before = Instant::now();
    hb.tick();
    let elapsed = before.elapsed().as_millis() as u64;
    
    // After first tick, cycle_number should be 1
    assert_eq!(hb.cycle_number(), 1, "After one tick, cycle_number should be 1");
    
    // Elapsed time should be at least 50ms (the sleep in tick) and less than 1 second
    assert!(elapsed >= 40, "Tick should take at least ~40ms to execute, got {}ms", elapsed);
    assert!(elapsed < 1000, "Tick should complete within ~1 second, got {}ms", elapsed);
    
    // The interval displayed is time since last tick (which was None), so it's 0.
    // After a second tick, the interval will reflect the real gap.
    let before2 = Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(100));
    hb.tick();
    let elapsed2 = before2.elapsed().as_millis() as u64;
    
    assert_eq!(hb.cycle_number(), 2, "After two ticks, cycle_number should be 2");
    assert!(elapsed2 >= 95, "Second tick interval should reflect the sleep + execution time, got {}ms", elapsed2);
    
    let details = format!(
        "cycle_after_1_tick={}, elapsed_ms={}, cycle_after_2_ticks={}, elapsed2_ms={}",
        1, elapsed, 2, elapsed2
    );
    
    write_test_log("tick_interval", true, &details);
}

#[test]
fn test_console_commands() {
    // Test Start command parsing
    let cmd = parse_console_input("start 1000");
    assert!(matches!(cmd, Some(ConsoleCommand::Start(1000))), 
            "Should parse 'start 1000' correctly");
    
    let cmd = parse_console_input("START 500");
    assert!(matches!(cmd, Some(ConsoleCommand::Start(500))), 
            "Should handle uppercase START");
    
    // Test Stop command parsing
    let cmd = parse_console_input("stop");
    assert!(matches!(cmd, Some(ConsoleCommand::Stop)), 
            "Should parse 'stop' correctly");
    
    let cmd = parse_console_input("STOP");
    assert!(matches!(cmd, Some(ConsoleCommand::Stop)), 
            "Should handle uppercase STOP");
    
    // Test Status command parsing
    let cmd = parse_console_input("status");
    assert!(matches!(cmd, Some(ConsoleCommand::Status)), 
            "Should parse 'status' correctly");
    
    let cmd = parse_console_input("STATUS");
    assert!(matches!(cmd, Some(ConsoleCommand::Status)), 
            "Should handle uppercase STATUS");
    
    // Test invalid commands
    assert!(parse_console_input("invalid").is_none(), "Should return None for invalid command");
    assert!(parse_console_input("").is_none(), "Should return None for empty string");
    assert!(parse_console_input("start").is_none(), "Should return None for 'start' without ms arg");
    
    // Test that Heartbeat responds correctly to console commands via its public interface
    let mut hb = Heartbeat::new(600);
    let initial_interval = hb.base_interval_ms();
    assert_eq!(initial_interval, 600, "Initial interval should be 600");
    
    hb.set_base_interval_ms(1000);
    let new_interval = hb.base_interval_ms();
    assert_eq!(new_interval, 1000, "After setting to 1000ms, interval should be 1000");
    
    let details =
        "start_1000_parsed=correct, stop_parsed=correct, status_parsed=correct, invalid_returns_none=true, \
         set_interval_works=true (600->1000)";
    
    write_test_log("console_commands", true, details);
}
