#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-backup-application: profile-driven backup/restore.
//!
//! Deja-Dup/duplicity-style profiles stored as INI-ish conf files under
//! `$XDG_CONFIG_HOME/sigmaos/backup-app/profiles/` (or
//! `SIGMAOS_BACKUP_APP_DIR`). Each profile names sources, a destination
//! directory, excludes, and a method (`tar` or `rsync`). Backups are
//! timestamped snapshots; restore extracts the newest or a named one.
//!
//! Env overrides: `SIGMAOS_BACKUP_APP_DIR`, `SIGMAOS_BACKUP_TAR`,
//! `SIGMAOS_BACKUP_RSYNC`, `SIGMAOS_BACKUP_NOW` (RFC3339-ish timestamp for
//! deterministic tests).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Profiles directory.
pub fn profiles_dir() -> PathBuf {
    if let Ok(d) = std::env::var("SIGMAOS_BACKUP_APP_DIR") {
        return PathBuf::from(d);
    }
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("HOME")
                .map(|h| PathBuf::from(h).join(".config"))
                .unwrap_or_else(|_| PathBuf::from("/tmp"))
        });
    base.join("sigmaos/backup-app/profiles")
}

fn bin(env: &str, default: &str) -> PathBuf {
    std::env::var(env)
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(default))
}

/// Backup method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// tar.gz snapshot archive.
    Tar,
    /// rsync mirror of the source tree.
    Rsync,
}

impl Method {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "tar" => Some(Self::Tar),
            "rsync" => Some(Self::Rsync),
            _ => None,
        }
    }
    /// As config string.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Tar => "tar",
            Self::Rsync => "rsync",
        }
    }
}

/// A backup profile.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    /// Profile name (file stem).
    pub name: String,
    /// Source paths to back up.
    pub sources: Vec<PathBuf>,
    /// Destination directory (created if missing).
    pub dest: PathBuf,
    /// Exclude globs/patterns.
    pub excludes: Vec<String>,
    /// Backup method.
    pub method: Method,
}

/// Render a profile to its conf-file text.
pub fn render_profile(p: &Profile) -> String {
    let mut s = String::new();
    s.push_str(&format!("method={}\n", p.method.as_str()));
    s.push_str(&format!("dest={}\n", p.dest.display()));
    for src in &p.sources {
        s.push_str(&format!("source={}\n", src.display()));
    }
    for ex in &p.excludes {
        s.push_str(&format!("exclude={}\n", ex));
    }
    s
}

/// Parse profile conf text.
pub fn parse_profile(name: &str, text: &str) -> io::Result<Profile> {
    let mut p = Profile {
        name: name.to_string(),
        sources: Vec::new(),
        dest: PathBuf::new(),
        excludes: Vec::new(),
        method: Method::Tar,
    };
    let mut saw_dest = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "method" => {
                p.method = Method::parse(v.trim())
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad method"))?;
            }
            "dest" => {
                p.dest = PathBuf::from(v.trim());
                saw_dest = true;
            }
            "source" => p.sources.push(PathBuf::from(v.trim())),
            "exclude" => p.excludes.push(v.trim().to_string()),
            _ => {}
        }
    }
    if !saw_dest || p.sources.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "profile needs dest= and at least one source=",
        ));
    }
    Ok(p)
}

/// Validate a profile name (used as file stem).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !name.starts_with('.')
}

/// Profile file path.
pub fn profile_path(name: &str) -> PathBuf {
    profiles_dir().join(format!("{name}.conf"))
}

/// Save profile atomically.
pub fn save_profile(p: &Profile) -> io::Result<()> {
    if !valid_name(&p.name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid profile name: {:?}", p.name),
        ));
    }
    let dir = profiles_dir();
    fs::create_dir_all(&dir)?;
    let path = profile_path(&p.name);
    let tmp = dir.join(format!(".{}.tmp", p.name));
    fs::write(&tmp, render_profile(p))?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Load a profile by name.
pub fn load_profile(name: &str) -> io::Result<Profile> {
    if !valid_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid profile name: {name:?}"),
        ));
    }
    let text = fs::read_to_string(profile_path(name))?;
    parse_profile(name, &text)
}

/// Remove a profile file.
pub fn remove_profile(name: &str) -> io::Result<()> {
    if !valid_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid profile name: {name:?}"),
        ));
    }
    fs::remove_file(profile_path(name))
}

/// List profile names.
pub fn list_profiles() -> io::Result<Vec<String>> {
    let dir = profiles_dir();
    let mut names = Vec::new();
    match fs::read_dir(&dir) {
        Ok(entries) => {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "conf") {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        names.push(stem.to_string());
                    }
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    names.sort();
    Ok(names)
}

// ---------- backup execution ----------

/// Timestamp string `YYYYMMDD-HHMMSS` (env-overridable for tests).
pub fn timestamp() -> String {
    if let Ok(t) = std::env::var("SIGMAOS_BACKUP_NOW") {
        return t;
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // civil-from-days algorithm (Howard Hinnant)
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if mo <= 2 { y + 1 } else { y };
    format!("{yr:04}{mo:02}{d:02}-{h:02}{m:02}{s:02}")
}

/// Run a command with a bounded wait.
fn run_bounded(cmd: &mut Command, timeout: Duration) -> io::Result<std::process::Output> {
    use std::io::Read;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut out = Vec::new();
    let mut err = Vec::new();
    if let Some(mut so) = child.stdout.take() {
        so.read_to_end(&mut out)?;
    }
    if let Some(mut se) = child.stderr.take() {
        se.read_to_end(&mut err)?;
    }
    let status = child.wait()?;
    Ok(std::process::Output {
        status,
        stdout: out,
        stderr: err,
    })
}

/// Build the tar argv for a profile run.
pub fn tar_args(p: &Profile, archive: &Path) -> Vec<String> {
    let mut args = vec![
        "-czf".to_string(),
        archive.display().to_string(),
        "--warning=no-file-changed".to_string(),
    ];
    for ex in &p.excludes {
        args.push("--exclude".to_string());
        args.push(ex.clone());
    }
    for src in &p.sources {
        args.push("-C".to_string());
        args.push(
            src.parent()
                .map(|x| x.display().to_string())
                .unwrap_or_else(|| "/".into()),
        );
        args.push(
            src.file_name()
                .map(|x| x.to_string_lossy().into_owned())
                .unwrap_or_else(|| src.display().to_string()),
        );
    }
    args
}

/// Build the rsync argv mirroring sources into `dest/<ts>/`.
pub fn rsync_args(p: &Profile, snapshot_dir: &Path) -> Vec<Vec<String>> {
    p.sources
        .iter()
        .map(|src| {
            let mut args = vec!["-a".to_string(), "--delete".to_string()];
            for ex in &p.excludes {
                args.push("--exclude".to_string());
                args.push(ex.clone());
            }
            args.push(src.display().to_string());
            // snapshot_dir exists → rsync places <src-basename>/ inside it
            args.push(snapshot_dir.display().to_string());
            args
        })
        .collect()
}

/// Execute a profile backup. Returns the snapshot path/dir created.
pub fn run_backup(p: &Profile, timeout: Duration) -> io::Result<PathBuf> {
    let ts = timestamp();
    fs::create_dir_all(&p.dest)?;
    match p.method {
        Method::Tar => {
            let archive = p.dest.join(format!("backup-{ts}.tar.gz"));
            let args = tar_args(p, &archive);
            let out = run_bounded(
                Command::new(bin("SIGMAOS_BACKUP_TAR", "tar")).args(&args),
                timeout,
            )?;
            if !out.status.success() {
                return Err(io::Error::other(format!(
                    "tar failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )));
            }
            Ok(archive)
        }
        Method::Rsync => {
            let snap = p.dest.join(format!("backup-{ts}"));
            fs::create_dir_all(&snap)?;
            for args in rsync_args(p, &snap) {
                let out = run_bounded(
                    Command::new(bin("SIGMAOS_BACKUP_RSYNC", "rsync")).args(&args),
                    timeout,
                )?;
                if !out.status.success() {
                    return Err(io::Error::other(format!(
                        "rsync failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    )));
                }
            }
            Ok(snap)
        }
    }
}

/// List snapshots for a profile (sorted newest last).
pub fn list_backups(p: &Profile) -> io::Result<Vec<PathBuf>> {
    let mut snaps: Vec<PathBuf> = Vec::new();
    match fs::read_dir(&p.dest) {
        Ok(entries) => {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let is_snap = match p.method {
                    Method::Tar => name.starts_with("backup-") && name.ends_with(".tar.gz"),
                    Method::Rsync => name.starts_with("backup-"),
                };
                if is_snap {
                    snaps.push(e.path());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    snaps.sort();
    Ok(snaps)
}

/// Verify a tar snapshot reads cleanly (`tar -tzf`).
pub fn verify_archive(archive: &Path, timeout: Duration) -> io::Result<()> {
    let out = run_bounded(
        Command::new(bin("SIGMAOS_BACKUP_TAR", "tar"))
            .args(["-tzf", &archive.display().to_string()]),
        timeout,
    )?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "archive corrupt: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

/// Restore: extract a tar snapshot into `target` (or newest if None).
pub fn restore_tar(archive: &Path, target: &Path, timeout: Duration) -> io::Result<()> {
    fs::create_dir_all(target)?;
    let out = run_bounded(
        Command::new(bin("SIGMAOS_BACKUP_TAR", "tar")).args([
            "-xzf",
            &archive.display().to_string(),
            "-C",
            &target.display().to_string(),
        ]),
        timeout,
    )?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "tar extract failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

/// Restore an rsync snapshot dir into `target`.
pub fn restore_rsync(snapshot: &Path, target: &Path, timeout: Duration) -> io::Result<()> {
    fs::create_dir_all(target)?;
    // copy each child of snapshot into target
    for e in fs::read_dir(snapshot)?.flatten() {
        let src = e.path();
        let dst = target.join(e.file_name());
        let args = vec![
            "-a".to_string(),
            src.display().to_string(),
            dst.display().to_string(),
        ];
        let out = run_bounded(
            Command::new(bin("SIGMAOS_BACKUP_RSYNC", "rsync")).args(&args),
            timeout,
        )?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "rsync restore failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serializes tests that mutate SIGMAOS_BACKUP_* env vars.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "sigmaos-backup-app-test-{}-{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn profile_roundtrip() {
        let p = Profile {
            name: "docs".into(),
            sources: vec![PathBuf::from("/home/u/docs")],
            dest: PathBuf::from("/backup/docs"),
            excludes: vec!["*.tmp".into(), "node_modules".into()],
            method: Method::Tar,
        };
        let text = render_profile(&p);
        let parsed = parse_profile("docs", &text).unwrap();
        assert_eq!(parsed, p);
    }

    #[test]
    fn parse_rejects_missing_dest() {
        let err = parse_profile("x", "source=/a\n").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn tar_backup_and_restore_e2e() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmpdir("e2e");
        let src = root.join("src");
        let dst = root.join("dst");
        let out = root.join("restore");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), "hello").unwrap();
        fs::write(src.join("sub/b.txt"), "world").unwrap();
        fs::create_dir_all(&dst).unwrap();

        std::env::set_var("SIGMAOS_BACKUP_NOW", "20240102-030405");
        std::env::set_var("SIGMAOS_BACKUP_APP_DIR", root.join("profiles"));
        let p = Profile {
            name: "t".into(),
            sources: vec![src.clone()],
            dest: dst.clone(),
            excludes: vec![],
            method: Method::Tar,
        };
        save_profile(&p).unwrap();
        let snap = run_backup(&p, Duration::from_secs(30)).unwrap();
        assert!(snap.exists());
        assert!(snap.to_string_lossy().contains("20240102-030405"));

        // verify + list
        verify_archive(&snap, Duration::from_secs(30)).unwrap();
        let snaps = list_backups(&p).unwrap();
        assert_eq!(snaps.len(), 1);

        // restore
        restore_tar(&snap, &out, Duration::from_secs(30)).unwrap();
        assert_eq!(fs::read_to_string(out.join("src/a.txt")).unwrap(), "hello");
        assert_eq!(
            fs::read_to_string(out.join("src/sub/b.txt")).unwrap(),
            "world"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rsync_backup_e2e() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmpdir("rsync");
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("f.txt"), "data").unwrap();

        std::env::set_var("SIGMAOS_BACKUP_NOW", "20240203-040506");
        let p = Profile {
            name: "r".into(),
            sources: vec![src.clone()],
            dest: dst.clone(),
            excludes: vec![],
            method: Method::Rsync,
        };
        let snap = run_backup(&p, Duration::from_secs(30)).unwrap();
        assert!(snap.is_dir());
        assert!(snap.join("src/f.txt").exists());
        let snaps = list_backups(&p).unwrap();
        assert_eq!(snaps.len(), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn valid_names() {
        assert!(valid_name("home-docs"));
        assert!(valid_name("a.b_c-1"));
        assert!(!valid_name(""));
        assert!(!valid_name("../evil"));
        assert!(!valid_name(".hidden"));
        assert!(!valid_name("bad name"));
    }
}
