//! tradingtask's command line in Phase 0: `--version` names the build, and everything else is refused until the
//! backup commands arrive (Stage 5, B46).

use std::process::{Command, Output};

fn tradingtask(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tradingtask"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn version_names_the_build() {
    let out = tradingtask(&["--version"]);
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let commit = option_env!("TRADING_COMMIT").unwrap_or("dev");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "tradingtask {} (commit {commit}, features: none)\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn everything_else_is_refused_until_the_backup_commands_come() {
    for args in [
        &[][..],
        &["copy", r"C:\TradingBackup", r"E:\TradingBackup"],
        &["prune", r"C:\TradingBackup", "--keep-days", "14"],
        &["--version", "--verbose"],
        &["-V"],
        &["version"],
    ] {
        let out = tradingtask(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            "Usage: tradingtask --version\nThe backup copy and clean-up commands come with the backups (Stage 5, B46).\n",
            "{args:?}"
        );
    }
}
