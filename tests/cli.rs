#[cfg(target_os = "linux")]
#[test]
fn a_full_stdout_reports_an_io_error() {
    use std::{fs::OpenOptions, process::Command};

    let repo = tempfile::tempdir().unwrap();
    for command in ["--help", "verify"] {
        let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_kyogo"))
            .arg("--root").arg(repo.path()).arg(command).stdout(full).output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(5), "{command}: {stderr}");
        assert!(stderr.starts_with("stdout: "), "{command}: {stderr}");
    }

    let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_kyogo"))
        .arg("--help").stdout(full.try_clone().unwrap()).stderr(full).status().unwrap();
    assert_eq!(status.code(), Some(5));
}
