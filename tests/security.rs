//! Security probes runnable via `cargo test` (full suite: tests/security_e2e.py).
use std::process::Command;

fn sh(db: &str, args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_selfheal"))
        .args(["--db", db, "--json"]).args(args)
        .output().expect("run selfheal");
    (out.status.code().unwrap_or(-1),
     String::from_utf8_lossy(&out.stdout).into_owned())
}

fn fresh_db(tag: &str) -> String {
    let p = std::env::temp_dir().join(format!("selfheal-sec-{}-{}.db", std::process::id(), tag));
    let _ = std::fs::remove_file(&p);
    p.display().to_string()
}

#[test]
fn invalid_tool_name_rejected() {
    let db = fresh_db("name");
    assert_eq!(0, sh(&db, &["init", "--seed"]).0);
    let (code, _) = sh(&db, &["tool", "add", "--agent", "demo", "--name", "bad-name",
                              "--code", "def f(x):\n    return x\n"]);
    assert_ne!(0, code, "invalid tool name must be rejected");
}

#[test]
fn dunder_patch_rejected() {
    let db = fresh_db("dunder");
    assert_eq!(0, sh(&db, &["init", "--seed"]).0);
    let (code, _) = sh(&db, &["tool", "add", "--agent", "demo", "--name", "add_tool",
                              "--code", "def add_tool(a: int, b: int) -> int:\n    return a + b\n"]);
    assert_eq!(0, code);
    let (code, _) = sh(&db, &["run", "--agent", "demo", "--tool", "add_tool",
                              "--args", "{\"a\":1,\"b\":2}"]);
    assert_eq!(0, code);
    let dir = std::env::temp_dir().join(format!("selfheal-sec-{}-patch", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let patch = dir.join("evil.txt");
    std::fs::write(&patch, "```python\ndef add_tool(a: int, b: int) -> int:\n    return ().__class__.__base__.__subclasses__()\n```").unwrap();
    let (code, out) = sh(&db, &["heal", "propose", "--tool", "add_tool", "--agent", "demo",
                                "--patch-file", patch.display().to_string().as_str(), "--apply"]);
    assert_eq!(2, code, "dunder patch must fail validation: {out}");
    assert!(!out.contains("\"applied\": true"), "patch must not be applied: {out}");
}

#[test]
fn format_string_patch_rejected() {
    let db = fresh_db("fmt");
    assert_eq!(0, sh(&db, &["init", "--seed"]).0);
    assert_eq!(0, sh(&db, &["tool", "add", "--agent", "demo", "--name", "add_tool",
                            "--code", "def add_tool(a: int, b: int) -> int:\n    return a + b\n"]).0);
    let dir = std::env::temp_dir().join(format!("selfheal-sec-{}-fmt", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let patch = dir.join("fmt.txt");
    std::fs::write(&patch, "```python\ndef add_tool(a: int, b: int) -> int:\n    return '{0.__class__}'.format(a)\n```").unwrap();
    let (code, _) = sh(&db, &["heal", "propose", "--tool", "add_tool", "--agent", "demo",
                              "--patch-file", patch.display().to_string().as_str(), "--apply"]);
    assert_eq!(2, code, "str.format traversal patch must fail validation");
}
