use super::*;

/// Checks the retained diagnostic before the CLI's own display limit can hide excess bytes.
#[test]
fn baseline_checkout_keeps_only_the_git_diagnostic_prefix() {
    let prefix = "x".repeat(8 * 1024);
    for notes in ["short", &prefix, &format!("{prefix}tail")] {
        let mut command = Command::new("sh");
        command.args(["-c", r#"printf '%s' "$0" >&2; exit 7"#, notes]);
        let error = baseline_git(&mut command, &["checkout".as_ref()]).unwrap_err();
        let message = error.to_string();
        let expected = if notes.len() > prefix.len() {
            "baseline Git operation failed (Git diagnostic truncated): "
        } else {
            "baseline Git operation failed: "
        };
        let retained = message
            .strip_prefix(expected)
            .expect("wrong truncation notice");
        assert_eq!(retained.len(), notes.len().min(prefix.len()));
        assert!(notes.starts_with(retained));
    }
}

/// A helper retains stderr until the caller acknowledges the rejection or the watchdog expires.
#[test]
fn baseline_rejects_excess_output_while_a_helper_holds_stderr() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("waiting"), "").unwrap();
    let mut command = Command::new("sh");
    command.current_dir(tmp.path()).args([
        "-c",
        r#"
        (
            for i in 1 2 3 4 5; do
                if test ! -e waiting; then exit 0; fi
                sleep 1
            done
            touch expired
        ) >/dev/null &
        printf overflow
    "#,
    ]);
    let error = baseline_output(&mut command, 4, "reply limit", "failed").unwrap_err();
    std::fs::remove_file(tmp.path().join("waiting")).unwrap();
    assert_eq!(error.to_string(), "reply limit");
    assert!(
        !tmp.path().join("expired").exists(),
        "waited for the helper to close stderr"
    );
}
