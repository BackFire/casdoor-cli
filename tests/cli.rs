use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
    time::Duration,
};
use tiny_http::{Response, Server};

fn run(args: &[&str], input: &str, endpoint: &str, success: bool) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_casdoor"))
        .env_clear()
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .env("CASDOOR_TOKEN", "dummy")
        .env("CASDOOR_ENDPOINT", endpoint)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !input.is_empty() {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.success(),
        success,
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = if success {
        assert!(out.stderr.is_empty());
        out.stdout
    } else {
        assert!(out.stdout.is_empty());
        out.stderr
    };
    assert!(!String::from_utf8_lossy(&raw).contains("dummy"));
    serde_json::from_slice(&raw).unwrap()
}
fn serve(paths: Vec<(String, Value)>, test: impl FnOnce(&str)) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let handle = std::thread::spawn(move || {
        for (path, body) in paths {
            let req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(req.url().split('?').next().unwrap(), path);
            assert!(
                req.headers()
                    .iter()
                    .any(|h| h.field.equiv("Authorization") && h.value.as_str() == "Bearer dummy")
            );
            let response = Response::from_string(body.to_string());
            req.respond(response).unwrap();
        }
    });
    test(&url);
    handle.join().unwrap()
}

#[test]
fn resources() {
    for kind in ["user", "role", "permission", "application"] {
        let get = format!("/api/get-{kind}");
        let row = json!({"owner":"org","name":"a","nested":{"access_token":"dummy"},"properties":{"large":9007199254740993_u64}});
        let ok = json!({"status":"ok","data":"Affected"});
        serve(
            vec![
                (
                    format!("{get}s"),
                    json!({"status":"ok","data":[],"data2":7}),
                ),
                (get.clone(), row.clone()),
                (format!("/api/add-{kind}"), ok.clone()),
                (get, row),
                (format!("/api/update-{kind}"), ok.clone()),
                (format!("/api/delete-{kind}"), ok),
            ],
            |url| {
                assert_eq!(
                    run(
                        &[
                            kind,
                            "list",
                            "--owner",
                            "org",
                            "--page",
                            "1",
                            "--page-size",
                            "5"
                        ],
                        "",
                        url,
                        true
                    )["total"],
                    7
                );
                assert_eq!(
                    run(&[kind, "get", "org/a"], "", url, true)["data"]["nested"]["access_token"],
                    "[REDACTED]"
                );
                run(
                    &[kind, "create", "--file", "-"],
                    r#"{"owner":"org","name":"a"}"#,
                    url,
                    true,
                );
                run(
                    &[kind, "update", "org/a", "--file", "-"],
                    r#"{"displayName":"new"}"#,
                    url,
                    true,
                );
                assert_eq!(
                    run(&[kind, "delete", "org/a"], "", url, true)["affected"],
                    true
                );
            },
        );
    }
}
#[test]
fn preview() {
    for (kind, action, flag, field, n) in [
        ("permission", "add-user", "--user", "users", 1),
        ("role", "remove-role", "--role", "roles", 0),
    ] {
        serve(
            vec![(
                format!("/api/get-{kind}"),
                json!({"owner":"org","name":"a","users":["org/x"],"roles":["org/x"],"large":9007199254740993_u64}),
            )],
            |url| {
                let v = run(
                    &[kind, action, "org/a", flag, "org/x", "--dry-run"],
                    "",
                    url,
                    true,
                );
                assert_eq!(v["dryRun"], true);
                assert_eq!(v["data"]["body"][field].as_array().unwrap().len(), n);
                assert_eq!(v["data"]["body"]["large"], 9007199254740993_u64)
            },
        );
    }
}
#[test]
fn errors() {
    for body in [json!(null), json!({"status":"error","msg":"dummy"})] {
        serve(vec![("/api/get-user".into(), body)], |url| {
            run(&["user", "get", "org/a"], "", url, false);
        });
    }
    for body in [
        "null",
        "{} {}",
        r#"{"owner":"org","name":"a","roles":["bad"]}"#,
    ] {
        run(
            &["role", "create", "--file", "-", "--dry-run"],
            body,
            "https://example.org",
            false,
        );
    }
    for endpoint in [
        "http://example.org",
        "https://user@example.org",
        "https://example.org/?q=1",
    ] {
        run(&["config", "show"], "", endpoint, false);
    }
}
#[test]
#[cfg(unix)]
fn config() {
    use std::os::unix::fs::PermissionsExt;
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(
        br#"{"defaultProfile":"p","profiles":{"p":{"owner":"org","clientSecret":"dummy"}}}"#,
    )
    .unwrap();
    let args = [
        "config",
        "show",
        "--config",
        file.path().to_str().unwrap(),
        "--show-secrets",
    ];
    assert_eq!(
        run(&args, "", "https://example.org", true)["data"]["owner"],
        "org"
    );
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o644))
        .unwrap();
    run(&args, "", "https://example.org", false);
}
