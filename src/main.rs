#![forbid(unsafe_code)]
//! SigmaOS-backup-application — CLI over profile-driven backups.
//!
//! Commands:
//!   profiles                     list profiles
//!   add <name> --source S... --dest D [--exclude E]... [--method tar|rsync]
//!   remove <name>
//!   show <name>
//!   run <name> [--timeout SECS]  execute backup now
//!   list <name>                  list snapshots
//!   verify <name> [snap]         verify archive (tar method)
//!   restore <name> [snap] --to DIR   restore newest or named snapshot

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use backup_application::{
    list_backups, list_profiles, load_profile, remove_profile, restore_rsync, restore_tar,
    run_backup, save_profile, valid_name, verify_archive, Method, Profile,
};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-backup-app: {msg}");
    ExitCode::from(1)
}

fn usage() -> ExitCode {
    eprintln!("usage: sigmaos-backup-app <profiles|add|remove|show|run|list|verify|restore> ...");
    ExitCode::from(2)
}

fn need_name(args: &[String]) -> Result<&str, String> {
    if !valid_name(&args[0]) {
        return Err(format!("invalid profile name: {:?}", args[0]));
    }
    Ok(&args[0])
}

fn timeout_arg(args: &[String]) -> Duration {
    for w in args.windows(2) {
        if w[0] == "--timeout" {
            if let Ok(s) = w[1].parse() {
                return Duration::from_secs(s);
            }
        }
    }
    Duration::from_secs(600)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        return usage();
    };
    let rest = &args[1..];
    match cmd.as_str() {
        "profiles" => match list_profiles() {
            Ok(names) => {
                for n in names {
                    println!("{n}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(format!("cannot list profiles: {e}")),
        },
        "add" => {
            if rest.is_empty() {
                return usage();
            }
            let name = match need_name(rest) {
                Ok(n) => n.to_string(),
                Err(e) => return fail(e),
            };
            let mut sources = Vec::new();
            let mut dest: Option<PathBuf> = None;
            let mut excludes = Vec::new();
            let mut method = Method::Tar;
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--source" => {
                        if let Some(v) = rest.get(i + 1) {
                            sources.push(PathBuf::from(v));
                            i += 2;
                        } else {
                            return fail("--source needs a value");
                        }
                    }
                    "--dest" => {
                        if let Some(v) = rest.get(i + 1) {
                            dest = Some(PathBuf::from(v));
                            i += 2;
                        } else {
                            return fail("--dest needs a value");
                        }
                    }
                    "--exclude" => {
                        if let Some(v) = rest.get(i + 1) {
                            excludes.push(v.clone());
                            i += 2;
                        } else {
                            return fail("--exclude needs a value");
                        }
                    }
                    "--method" => {
                        match rest.get(i + 1).map(|s| s.as_str()) {
                            Some("tar") => method = Method::Tar,
                            Some("rsync") => method = Method::Rsync,
                            _ => return fail("--method must be tar|rsync"),
                        }
                        i += 2;
                    }
                    other => return fail(format!("unknown option: {other}")),
                }
            }
            let Some(dest) = dest else {
                return fail("--dest is required");
            };
            if sources.is_empty() {
                return fail("at least one --source is required");
            }
            for s in &sources {
                if !s.exists() {
                    return fail(format!("source does not exist: {}", s.display()));
                }
            }
            let p = Profile {
                name,
                sources,
                dest,
                excludes,
                method,
            };
            match save_profile(&p) {
                Ok(()) => {
                    println!("saved profile {}", p.name);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("cannot save profile: {e}")),
            }
        }
        "remove" => {
            let Some(name) = rest.first() else {
                return usage();
            };
            match remove_profile(name) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(format!("cannot remove {name}: {e}")),
            }
        }
        "show" => {
            let Some(name) = rest.first() else {
                return usage();
            };
            match load_profile(name) {
                Ok(p) => {
                    print!("{}", backup_application::render_profile(&p));
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("cannot load {name}: {e}")),
            }
        }
        "run" => {
            let Some(name) = rest.first() else {
                return usage();
            };
            match load_profile(name) {
                Ok(p) => match run_backup(&p, timeout_arg(rest)) {
                    Ok(snap) => {
                        println!("{}", snap.display());
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(format!("backup failed: {e}")),
                },
                Err(e) => fail(format!("cannot load {name}: {e}")),
            }
        }
        "list" => {
            let Some(name) = rest.first() else {
                return usage();
            };
            match load_profile(name) {
                Ok(p) => match list_backups(&p) {
                    Ok(snaps) => {
                        for s in snaps {
                            println!("{}", s.display());
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(format!("cannot list backups: {e}")),
                },
                Err(e) => fail(format!("cannot load {name}: {e}")),
            }
        }
        "verify" => {
            let Some(name) = rest.first() else {
                return usage();
            };
            match load_profile(name) {
                Ok(p) => {
                    let snaps = match list_backups(&p) {
                        Ok(s) => s,
                        Err(e) => return fail(format!("cannot list backups: {e}")),
                    };
                    let Some(snap) = rest
                        .get(1)
                        .and_then(|n| snaps.iter().find(|s| s.ends_with(n)).cloned())
                        .or_else(|| snaps.last().cloned())
                    else {
                        return fail("no snapshots found");
                    };
                    match verify_archive(&snap, timeout_arg(rest)) {
                        Ok(()) => {
                            println!("OK {}", snap.display());
                            ExitCode::SUCCESS
                        }
                        Err(e) => fail(format!("verify failed: {e}")),
                    }
                }
                Err(e) => fail(format!("cannot load {name}: {e}")),
            }
        }
        "restore" => {
            let (Some(name), Some(target)) = (rest.first(), {
                let mut t = None;
                let mut i = 1;
                while i < rest.len() {
                    if rest[i] == "--to" {
                        t = rest.get(i + 1).map(PathBuf::from);
                        break;
                    }
                    i += 1;
                }
                t
            }) else {
                return usage();
            };
            match load_profile(name) {
                Ok(p) => {
                    let snaps = match list_backups(&p) {
                        Ok(s) => s,
                        Err(e) => return fail(format!("cannot list backups: {e}")),
                    };
                    let snap_name = rest.get(1).filter(|s| *s != "--to").cloned();
                    let Some(snap) = snap_name
                        .as_ref()
                        .and_then(|n| snaps.iter().find(|s| s.ends_with(n.as_str())).cloned())
                        .or_else(|| snaps.last().cloned())
                    else {
                        return fail("no snapshots found");
                    };
                    let res = match p.method {
                        Method::Tar => restore_tar(&snap, &target, timeout_arg(rest)),
                        Method::Rsync => restore_rsync(&snap, &target, timeout_arg(rest)),
                    };
                    match res {
                        Ok(()) => {
                            println!("restored {} -> {}", snap.display(), target.display());
                            ExitCode::SUCCESS
                        }
                        Err(e) => fail(format!("restore failed: {e}")),
                    }
                }
                Err(e) => fail(format!("cannot load {name}: {e}")),
            }
        }
        _ => usage(),
    }
}
