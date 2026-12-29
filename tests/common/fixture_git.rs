use std::{path::Path, process::Command as GitCommand};

/// Runs fixture-owned Git without inheriting repository or index overrides from hooks.
pub fn run(root: &Path, args: &[&str]) -> Vec<u8> {
    let mut command = GitCommand::new("git");
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(name);
        }
    }
    let output = command.current_dir(root).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}
