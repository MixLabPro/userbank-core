//! Standalone process test. Every path is temporary; there is no desktop or service.
use serde_json::{json, Value};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn run(root: &Path, args: &[&str], data: Value) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_userbank-memory"))
        .env_clear()
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("AGENTOS_MEMORY_HOME", root.join(".userbank"))
        .envs(std::env::vars_os().filter(|(k, _)| k.eq_ignore_ascii_case("SystemRoot")))
        .current_dir(root)
        .arg("memory")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(data.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn independent_cli_exchanges_checkpoints_and_leaves_long_term_memory_separate() {
    let temp = tempfile::tempdir().unwrap();
    let root = userbank_memory::access::physical(temp.path()).unwrap();
    let bank = root.join(".userbank");
    std::fs::create_dir(&bank).unwrap();
    let grant =
        json!({"projects":[{"id":"example","name":"Demo","generation":"test","root":root}]});
    std::fs::write(bank.join("agentos.json"), grant.to_string()).unwrap();
    let ask = |client: &str, session: &str, prompt: &str| {
        run(
            &root,
            &["hook", client],
            json!({"hook_event_name":"UserPromptSubmit","session_id":session,"prompt":prompt,"cwd":root}),
        )
    };
    assert_eq!(ask("codex", "a", "修好导出"), json!({}));
    run(
        &root,
        &["hook", "codex"],
        json!({"hook_event_name":"Stop","session_id":"a","cwd":root,
        "last_assistant_message":"已修复 export.ts。测试通过。"}),
    );
    assert!(ask("claude", "b", "继续").to_string().contains("export.ts"));
    assert_eq!(ask("claude", "b", "继续"), json!({}));
    assert_eq!(
        run(&root, &["overview", "--scope", "project"], Value::Null)["total"],
        0
    );
    let write = json!({"request_id":"one","scope":"project","kind":"decision","title":"Export","body":"Offline CSV"});
    let receipt = run(&root, &["write"], write.clone());
    assert_eq!(run(&root, &["write"], write), receipt);
    let id = receipt["id"].as_str().unwrap();
    assert_eq!(
        run(&root, &["read", id, "--scope", "project"], Value::Null)["body"],
        "Offline CSV"
    );
    assert_eq!(run(&root, &["overview"], Value::Null)["total"], 0);
}
