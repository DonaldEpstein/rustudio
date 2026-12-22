//! `--playtest-only <place>` opens one window straight into Play and refuses
//! invalid combinations before any window opens (src/lib.rs argument parsing).

fn run(args: &[&str]) -> (i32, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_rustudio"))
        .args(args)
        .env("RUSTUDIO_NO_AUDIO", "1")
        .env("RUSTUDIO_NO_DIALOG", "1")
        .output()
        .expect("run rustudio");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn playtest_only_without_a_place_is_rejected() {
    let (code, err) = run(&["--playtest-only"]);
    assert_eq!(code, 2, "stderr: {err}");
    assert!(err.contains("no place file given"), "stderr: {err}");
}

#[test]
fn playtest_only_with_a_missing_file_is_rejected() {
    let missing = std::env::temp_dir().join("rustudio-playtest-only-missing.rbxl");
    let _ = std::fs::remove_file(&missing);
    let (code, err) = run(&["--playtest-only", missing.to_str().unwrap()]);
    assert_eq!(code, 2, "stderr: {err}");
    assert!(err.contains("no such place file"), "stderr: {err}");
}

#[test]
fn playtest_only_rejects_a_second_mode_flag() {
    let place = std::env::temp_dir().join(format!("rustudio-playtest-only-{}.rbxl", std::process::id()));
    std::fs::write(&place, b"").unwrap();
    let place_str = place.to_str().unwrap();
    for flag in ["--headless", "--no-render", "--self-test", "--bench"] {
        let mut args = vec!["--playtest-only", place_str, flag];
        if flag == "--self-test" || flag == "--bench" {
            args.push("out.json");
        }
        let (code, err) = run(&args);
        assert_eq!(code, 2, "{flag}: stderr: {err}");
        assert!(err.contains("a window and one Play session only"), "{flag}: stderr: {err}");
    }
    let _ = std::fs::remove_file(&place);
}
