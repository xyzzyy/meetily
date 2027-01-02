use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

/// The app stops an idle helper itself. A helper that also stops itself can do
/// so right after a failed request, and send a second line that the app did not
/// ask for.
#[test]
fn failed_request_after_a_quiet_period_keeps_the_helper_alive() {
    let mut helper = Command::new(env!("CARGO_BIN_EXE_llama-helper"))
        .env("LLAMA_IDLE_TIMEOUT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = helper.stdin.take().unwrap();
    let mut lines = BufReader::new(helper.stdout.take().unwrap()).lines();

    sleep(Duration::from_millis(2500));
    // A file that exists and is not a model.
    let not_a_model = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "type": "generate", "prompt": "p", "model_path": not_a_model,
            "max_tokens": 1, "context_size": 2048, "temperature": 1.0, "top_k": 1,
            "top_p": 1.0, "presence_penalty": 0.0, "frequency_penalty": 0.0,
            "repeat_penalty": 1.0, "penalty_last_n": 0, "stop_tokens": []
        })
    )
    .unwrap();
    let failed = lines.next().unwrap().unwrap();
    assert!(failed.contains("Failed to load model"), "{failed}");

    // The old helper can be gone already, so ignore a write error.
    let _ = writeln!(stdin, r#"{{"type":"ping"}}"#);
    let answer = lines.next().unwrap().unwrap();
    assert_eq!(answer, r#"{"type":"pong"}"#);

    drop(stdin);
    helper.wait().unwrap();
}
