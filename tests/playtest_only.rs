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
    let clashes: [&[&str]; 6] = [
        &["--self-test", "out.json"],
        &["--bench", "out.json"],
        &["--ui-shots", "out"],
        &["--demo"],
        &["--play-multi", "2"],
        &["--team-create", "1", "2"],
    ];
    for extra in clashes {
        let mut args = vec!["--playtest-only", place_str];
        args.extend_from_slice(extra);
        let (code, err) = run(&args);
        assert_eq!(code, 2, "{extra:?}: stderr: {err}");
        assert!(err.contains("a window and one Play session only"), "{extra:?}: stderr: {err}");
    }
    let _ = std::fs::remove_file(&place);
}

#[test]
fn playtest_only_accepts_screenshot_headless_and_no_render() {
    let place = std::env::temp_dir().join(format!("rustudio-playtest-only-ok-{}.rbxl", std::process::id()));
    std::fs::write(&place, b"").unwrap();
    let shot = std::env::temp_dir().join(format!("rustudio-playtest-only-ok-{}.png", std::process::id()));
    let place_str = place.to_str().unwrap();
    let shot_str = shot.to_str().unwrap();
    for extra in [&["--screenshot", shot_str][..], &["--headless"][..], &["--no-render"][..]] {
        let mut args = vec!["--playtest-only", place_str];
        args.extend_from_slice(extra);
        let (_, err) = run(&args);
        assert!(!err.contains("a window and one Play session only"), "{extra:?}: stderr: {err}");
    }
    let _ = std::fs::remove_file(&place);
    let _ = std::fs::remove_file(&shot);
}

#[test]
fn playtest_only_with_an_unparsable_file_exits_with_a_message() {
    let place = std::env::temp_dir().join(format!("rustudio-playtest-only-bad-{}.rbxl", std::process::id()));
    std::fs::write(&place, b"not a roblox place").unwrap();
    let (code, err) = run(&["--playtest-only", place.to_str().unwrap(), "--headless"]);
    let _ = std::fs::remove_file(&place);
    assert_eq!(code, 2, "stderr: {err}");
    assert!(err.contains("--playtest-only: could not open"), "stderr: {err}");
}
