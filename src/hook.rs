use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const MARKER: &str = "# trackit-hook v1";
const BACKUP: &str = "pre-commit.trackit-backup";

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Installed,
    Updated,
    Unchanged,
    Replaced(PathBuf),
}

/// Path of the pre-commit hook for the repository containing `root`, honoring core.hooksPath.
pub fn hook_path(root: &Path) -> Result<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--git-path", "hooks/pre-commit"])
        .output()?;
    if !out.status.success() {
        bail!(
            "not a git repository: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    Ok(if p.is_absolute() { p } else { root.join(p) })
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Hook script running `exe` on `target` (the scanned root relative to the repo top).
pub fn script(exe: &Path, target: &str) -> String {
    format!(
        "#!/bin/sh\n\
         {MARKER}: installed by `trackit hook install`, remove with `trackit hook uninstall`.\n\
         # Gates the staged changes against the baseline. Skip once with: git commit --no-verify\n\
         TRACKIT=${{TRACKIT:-{}}}\n\
         [ -x \"$TRACKIT\" ] || TRACKIT=trackit\n\
         cd \"$(git rev-parse --show-toplevel)\" || exit 1\n\
         exec \"$TRACKIT\" check --staged --top 10 {}\n",
        sh_quote(&exe.to_string_lossy()),
        sh_quote(if target.is_empty() { "." } else { target })
    )
}

fn top_relative(root: &Path) -> String {
    crate::history::discover(root)
        .map(|(_, p)| p.trim_end_matches('/').to_string())
        .unwrap_or_default()
}

/// Install or refresh the hook; a foreign hook is kept unless `force`, which moves it aside.
pub fn install(root: &Path, exe: &Path, force: bool) -> Result<(PathBuf, Outcome)> {
    let path = hook_path(root)?;
    let want = script(exe, &top_relative(root));
    let outcome = match std::fs::read_to_string(&path) {
        Ok(cur) if cur == want => return Ok((path, Outcome::Unchanged)),
        Ok(cur) if cur.contains(MARKER) => Outcome::Updated,
        Ok(_) if !force => bail!(
            "{} exists and was not installed by trackit; rerun with --force to move it to {BACKUP}",
            path.display()
        ),
        Ok(_) => {
            let backup = path.with_file_name(BACKUP);
            if backup.exists() {
                bail!("{} already exists; remove it first", backup.display());
            }
            std::fs::rename(&path, &backup)?;
            Outcome::Replaced(backup)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Outcome::Installed,
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, want)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok((path, outcome))
}

/// Remove the hook if trackit wrote it, restoring a hook moved aside by `--force`.
pub fn uninstall(root: &Path) -> Result<(PathBuf, bool)> {
    let path = hook_path(root)?;
    match std::fs::read_to_string(&path) {
        Ok(cur) if cur.contains(MARKER) => {
            std::fs::remove_file(&path)?;
            let backup = path.with_file_name(BACKUP);
            if backup.exists() {
                std::fs::rename(&backup, &path)?;
            }
            Ok((path, true))
        }
        Ok(_) => bail!(
            "{} was not installed by trackit; leaving it",
            path.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((path, false)),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_is_idempotent_and_guards_foreign_hooks() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/out/hook-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pkg")).unwrap();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        let root = dir.join("pkg").canonicalize().unwrap();
        let exe = Path::new("/opt/it's/trackit");
        let (p, o) = install(&root, exe, false).unwrap();
        assert_eq!(o, Outcome::Installed);
        let body = std::fs::read_to_string(&p).unwrap();
        assert!(body.contains("'/opt/it'\\''s/trackit'"));
        assert!(body.contains("check --staged --top 10 'pkg'"));
        let line = body.lines().find(|l| l.starts_with("TRACKIT=")).unwrap();
        let out = Command::new("sh")
            .arg("-c")
            .arg(format!("{line}; printf %s \"$TRACKIT\""))
            .env_remove("TRACKIT")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "/opt/it's/trackit");
        assert_eq!(install(&root, exe, false).unwrap().1, Outcome::Unchanged);
        assert_eq!(
            install(&root, Path::new("/x/trackit"), false).unwrap().1,
            Outcome::Updated
        );
        std::fs::write(&p, "#!/bin/sh\necho mine\n").unwrap();
        assert!(install(&root, exe, false).is_err());
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "#!/bin/sh\necho mine\n"
        );
        let (_, o) = install(&root, exe, true).unwrap();
        assert!(matches!(o, Outcome::Replaced(_)));
        assert!(uninstall(&root).unwrap().1);
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "#!/bin/sh\necho mine\n"
        );
        assert!(uninstall(&root).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
