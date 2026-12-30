// Standalone native subprocess used by Windows and Unix harness tests.
use std::{io::{self, Write}, thread::sleep, time::Duration};
fn emit(line: &str) { println!("{line}"); io::stdout().flush().unwrap(); }
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let codex = !args.iter().any(|s| s == "--output-format");
    let scenario = args.iter().find(|s| s.starts_with("fixture-")).unwrap();
    if scenario == "fixture-silent" {
        sleep(Duration::from_secs(30));
        return;
    }
    if scenario == "fixture-heartbeat" || scenario == "fixture-hard" {
        let count = if scenario == "fixture-hard" { 100 } else { 8 };
        for _ in 0..count {
            emit(r#"{"type":"heartbeat","status":"running"}"#);
            sleep(Duration::from_millis(300));
        }
    }
    if scenario == "fixture-grace" { sleep(Duration::from_millis(1300)); }
    if scenario == "fixture-noise" {
        for _ in 0..100 {
            emit(r#"{"type":"unrelated_log","text":"noise"}"#);
            sleep(Duration::from_millis(300));
        }
    }
    if codex {
        emit(r#"{"type":"item.completed","item":{"type":"agent_message","phase":"final_answer","text":"fixture complete"}}"#);
        emit(r#"{"type":"turn.completed"}"#);
    } else {
        emit(r#"{"type":"result","is_error":false,"result":"fixture complete"}"#);
    }
    if scenario == "fixture-linger" { sleep(Duration::from_secs(30)); }
}
