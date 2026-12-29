use std::{net::TcpListener, process::Command};

fn zap() -> Command {
    Command::new(env!("CARGO_BIN_EXE_zap-server"))
}

#[test]
fn check_validates_without_binding_or_starting_php() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = dir.path().join("site config.toml");
    std::fs::write(
        &config,
        format!(
            "listen = \"{}\"\ndocument_root = '.'\n[php_pool]\nexecutable = 'missing-php'\n",
            listener.local_addr().unwrap()
        ),
    )
    .unwrap();
    let result = zap().args(["check", "-c"]).arg(&config).output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("php_pool.executable"));
    std::fs::write(
        &config,
        format!(
            "listen = \"{}\"\ndocument_root = '.'\n",
            listener.local_addr().unwrap()
        ),
    )
    .unwrap();
    let result = zap()
        .args(["check", "--config"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
}

#[test]
fn check_rejects_invalid_scaling_limits() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("zap.toml");
    for options in [
        "max_workers = 1",
        "max_workers = 65",
        "idle_timeout_seconds = 0",
    ] {
        std::fs::write(
            &config,
            format!(
                "document_root = '.'\n[php_pool]\nexecutable = 'php-cgi'\nworkers = 2\n{options}\n"
            ),
        )
        .unwrap();
        let result = zap().args(["check", "-c"]).arg(&config).output().unwrap();
        assert!(!result.status.success(), "{options}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("php_pool requires"));
    }
}

#[test]
fn cli_rejects_bad_arguments_and_supports_help_without_config() {
    let dir = tempfile::tempdir().unwrap();
    let help = zap()
        .current_dir(dir.path())
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("serve"));
    for args in [["serve", "--config"], ["check", "--unknown"]] {
        assert_eq!(zap().args(args).output().unwrap().status.code(), Some(2));
    }
}
