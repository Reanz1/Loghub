use std::process::{Command, Output};

const GOOD_FP: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

fn tmp_config(name: &str, body: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("loghub-cli-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("collector.toml");
    std::fs::write(&p, body).unwrap();
    p
}

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_loghub-collector"));
    for v in [
        "LOGHUB_HUB_URL",
        "LOGHUB_TOKEN",
        "LOGHUB_FINGERPRINT",
        "LOGHUB_STATE_DIR",
        "DOCKER_HOST",
    ] {
        c.env_remove(v);
    }
    c
}

fn run(c: &mut Command) -> (i32, String, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = c.output().unwrap();
    (
        status.code().unwrap(),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

#[test]
fn missing_hub_url_exits_2() {
    let cfg = tmp_config("missing", "");
    let (code, _, err) = run(bin().args(["check", "--config"]).arg(&cfg));
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("config: hub_url missing"), "{err}");
}

#[test]
fn bad_fingerprint_exits_2() {
    let cfg = tmp_config(
        "badfp",
        "hub_url = \"wss://127.0.0.1:9\"\ntoken = \"t\"\nfingerprint = \"sha256:zz\"\n",
    );
    let (code, _, err) = run(bin().args(["run", "--config"]).arg(&cfg));
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("config: fingerprint"), "{err}");
}

#[test]
fn non_wss_hub_url_exits_2() {
    let cfg = tmp_config(
        "nowss",
        &format!("hub_url = \"ws://127.0.0.1:9\"\ntoken = \"t\"\nfingerprint = \"{GOOD_FP}\"\n"),
    );
    let (code, _, err) = run(bin().args(["check", "--config"]).arg(&cfg));
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("config: hub_url"), "{err}");
}

#[test]
fn env_overrides_file() {
    // File has no hub_url; env supplies a non-wss one, so the error is about
    // the scheme (proves env was read) and not "missing".
    let cfg = tmp_config(
        "env",
        &format!("token = \"t\"\nfingerprint = \"{GOOD_FP}\"\n"),
    );
    let (code, _, err) = run(bin()
        .env("LOGHUB_HUB_URL", "http://example.invalid")
        .args(["check", "--config"])
        .arg(&cfg));
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("config: hub_url must use wss"), "{err}");
    assert!(!err.contains("missing"), "{err}");
}

#[test]
fn help_lists_subcommands() {
    let (code, out, _) = run(bin().arg("--help"));
    assert_eq!(code, 0);
    assert!(out.contains("run"), "{out}");
    assert!(out.contains("check"), "{out}");
}

#[test]
fn token_never_logged() {
    let cfg = tmp_config(
        "tok",
        &format!("hub_url = \"ws://x\"\ntoken = \"SECRETTOKEN123\"\nfingerprint = \"{GOOD_FP}\"\n"),
    );
    let (_, out, err) = run(bin().args(["check", "--config"]).arg(&cfg));
    assert!(!out.contains("SECRETTOKEN123") && !err.contains("SECRETTOKEN123"));
}
