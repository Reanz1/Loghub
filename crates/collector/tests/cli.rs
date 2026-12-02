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
        "LOGHUB_MODE",
        "LOGHUB_LISTEN",
        "LOGHUB_ALLOW_FROM",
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
    assert!(out.contains("fingerprint"), "{out}");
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

fn fresh_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("loghub-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn listen_bin(state: &std::path::Path, listen: &str) -> Command {
    let mut c = bin();
    c.env("LOGHUB_MODE", "listen")
        .env("LOGHUB_LISTEN", listen)
        .env("LOGHUB_TOKEN", "t")
        .env("LOGHUB_FINGERPRINT", GOOD_FP)
        .env("LOGHUB_STATE_DIR", state);
    c
}

#[test]
fn fingerprint_without_certificate_exits_1() {
    let dir = fresh_dir("fp-none");
    let (code, out, err) = run(listen_bin(&dir, "127.0.0.1:0").arg("fingerprint"));
    assert_eq!(code, 1, "{err}");
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("no listen certificate yet"), "{err}");
}

#[test]
fn fingerprint_prints_the_identity() {
    let dir = fresh_dir("fp-some");
    let id = loghub_collector::identity::load_or_create(&dir).unwrap();
    let (code, out, err) = run(listen_bin(&dir, "127.0.0.1:0").arg("fingerprint"));
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, format!("{}\n", id.fingerprint));
}

#[test]
fn listen_mode_runs_without_hub_url() {
    let dir = fresh_dir("listen-run");
    let mut child = listen_bin(&dir, "127.0.0.1:0")
        .arg("run")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Read stderr on a thread; it reports the "listening" line and returns
    // the whole text at EOF.
    let stderr = child.stderr.take().unwrap();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        use std::io::BufRead;
        let mut all = String::new();
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            if line.contains("listening for the hub") {
                let _ = seen_tx.send(());
            }
            all.push_str(&line);
            all.push('\n');
        }
        all
    });
    seen_rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("collector never logged \"listening for the hub\"");
    assert!(dir.join(loghub_collector::identity::CERT_FILE).exists());
    // SIGTERM is caught once its bit is set in SigCgt (/proc/<pid>/status).
    let status = format!("/proc/{}/status", child.id());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let caught = std::fs::read_to_string(&status)
            .ok()
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("SigCgt:").map(|v| v.trim().to_string()))
            })
            .and_then(|v| u64::from_str_radix(&v, 16).ok())
            .is_some_and(|m| m & (1 << (15 - 1)) != 0);
        if caught {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no SIGTERM handler");
        assert!(
            child.try_wait().unwrap().is_none(),
            "collector exited early"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    let err = reader.join().unwrap();
    assert_eq!(status.code(), Some(0), "{err}");
    assert!(err.contains("stop signal received"), "{err}");
}

#[test]
fn listen_port_in_use_exits_1() {
    let dir = fresh_dir("listen-busy");
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = held.local_addr().unwrap().to_string();
    let (code, _, err) = run(listen_bin(&dir, &addr).arg("run"));
    assert_eq!(code, 1, "{err}");
    assert!(err.contains(&addr), "{err}");
}
