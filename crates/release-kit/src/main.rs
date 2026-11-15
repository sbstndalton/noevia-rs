//! `release-kit`: the web release kit's checks and helpers as one binary (inert: no kit script
//! calls it yet). Prints no env value except a switch's own.
//!
//!   release-kit check-switch-rows <tree> [--kit <dir>]   check-switch-rows.sh (tables: KIT_WEB_SWITCHES /
//!                                                       KIT_SWITCH_CODE, else <dir>/web-switches.txt ...)
//!   release-kit stamp <file> <KIND> [--append] < body    stamp.sh
//!   release-kit stamp --check <file>                     stamp.sh --check
//!   release-kit side-reads <tree> <KEY>                  kit_reads_sides
//!   release-kit clock <forward|rollback>                 kit_clock (KIT_PREFIX, default kit)
//!   release-kit running <name>...                        kit_running over `ps -eo args`
//!   release-kit conf <kit.conf>                          kit_conf: prints the key names read
//!   release-kit env-keys-differing <a> <b>               env_keys_differing (names only)
//!   release-kit switch-plan <KEY> <NEW|-> <OLD|-> --table F --env F --override F --base F
//!       [--container V|-] [--anchor AK] [--write-env F --write-override F]
//!                                                       switch.sh's argument and file checks, edits and DRY digest

use release_kit::{clock, conf, env, reads, rows, running, stamp, switch};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn usage() -> ExitCode {
    eprintln!("usage: release-kit <check-switch-rows|stamp|side-reads|clock|running|conf|env-keys-differing|switch-plan> ... (see the source header)");
    ExitCode::from(2)
}

fn print_lines(lines: &[Vec<u8>]) {
    let mut o = std::io::stdout().lock();
    for l in lines {
        let _ = o.write_all(l);
        let _ = o.write_all(b"\n");
    }
}

/// `${N:?what}`: bash prints `<n>: <what>` and exits 127.
fn missing(n: usize, what: &str) -> ExitCode {
    eprintln!("release-kit: {n}: {what}");
    ExitCode::from(127)
}

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn check_switch_rows(args: &[String]) -> ExitCode {
    let Some(tree) = args.first() else {
        return missing(1, "release tree");
    };
    let kit = opt(args, "--kit").map(PathBuf::from);
    let table = |var: &str, name: &str| -> Option<PathBuf> {
        std::env::var_os(var)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| kit.as_ref().map(|k| k.join(name)))
    };
    let (Some(ws), Some(sc)) = (
        table("KIT_WEB_SWITCHES", "web-switches.txt"),
        table("KIT_SWITCH_CODE", "switch-code.txt"),
    ) else {
        println!("rows_error=tables_missing");
        return ExitCode::from(64);
    };
    let r = rows::check(Path::new(tree), &ws, &sc);
    print_lines(&r.lines);
    ExitCode::from(r.code)
}

fn host() -> String {
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default();
    stamp::short_host(&raw)
}

fn mtime(p: &Path) -> Option<i64> {
    let m = std::fs::metadata(p).ok()?.modified().ok()?;
    let d = m.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(d.as_secs()).ok()
}

fn stamp_cmd(args: &[String]) -> ExitCode {
    let o = if args.first().map(String::as_str) == Some("--check") {
        let Some(f) = args.get(1) else {
            return missing(2, "file");
        };
        let p = Path::new(f);
        let (Some(m), Ok(text)) = (mtime(p), std::fs::read(p)) else {
            eprintln!("release-kit: cannot read {f}");
            return ExitCode::from(1);
        };
        let first = release_kit::records(&text).into_iter().next().unwrap_or_default();
        stamp::check(p, first, m)
    } else {
        let Some(f) = args.first() else {
            return missing(1, "file");
        };
        let Some(kind) = args.get(1) else {
            return missing(2, "kind");
        };
        if !stamp::kind_ok(kind) {
            println!("stamp_error=kind");
            return ExitCode::from(64);
        }
        let mut body = Vec::new();
        if std::io::stdin().read_to_end(&mut body).is_err() {
            return ExitCode::from(1);
        }
        stamp::write(Path::new(f), kind, args.get(2).map(String::as_str), &body, clock::now(), &host())
    };
    if !o.stdout.is_empty() {
        println!("{}", o.stdout);
    }
    if !o.stderr.is_empty() {
        eprintln!("{}", o.stderr);
    }
    ExitCode::from(o.code)
}

fn read_or_exit(p: &str) -> Result<Vec<u8>, ExitCode> {
    std::fs::read(p).map_err(|_| {
        eprintln!("release-kit: cannot read {p}");
        ExitCode::from(1)
    })
}

fn value(a: &str) -> Option<&[u8]> {
    (a != "-").then_some(a.as_bytes())
}

fn switch_plan(args: &[String]) -> ExitCode {
    let (Some(key), Some(new), Some(old)) = (args.first(), args.get(1), args.get(2)) else {
        return usage();
    };
    let need = |n: &str| opt(args, n);
    let (Some(t), Some(e), Some(o), Some(b)) = (need("--table"), need("--env"), need("--override"), need("--base")) else {
        return usage();
    };
    let mut files = Vec::with_capacity(4);
    for p in [&t, &e, &o, &b] {
        match read_or_exit(p) {
            Ok(f) => files.push(f),
            Err(c) => return c,
        }
    }
    let [table, env_t, ovr_t, base_t] = <[Vec<u8>; 4]>::try_from(files).unwrap_or_default();
    let r = std::env::var("ROLLBACK").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "0".into());
    let ak = need("--anchor").filter(|a| !a.is_empty()).unwrap_or_else(|| "NOEVIA_RUST_STATS".into());
    let container = need("--container");
    let i = switch::Inputs {
        table: &table,
        key: key.as_bytes(),
        new: value(new),
        old: value(old),
        r: r.as_bytes(),
        anchor_key: ak.as_bytes(),
    };
    let result = switch::check_arguments(&i)
        .and_then(|()| switch::check_files(&i, &env_t, &ovr_t, &base_t, container.as_deref().and_then(value)))
        .and_then(|()| switch::edit(&i, &env_t, &ovr_t));
    match result {
        Err(refusal) => {
            println!("{}", refusal.error);
            ExitCode::from(refusal.code)
        }
        Ok(edit) => {
            for (flag, bytes) in [("--write-env", &edit.env), ("--write-override", &edit.override_yml)] {
                if let Some(p) = need(flag) {
                    if std::fs::write(&p, bytes).is_err() {
                        eprintln!("release-kit: cannot write {p}");
                        return ExitCode::from(1);
                    }
                }
            }
            println!(
                "switch_plan=ok {key}=[{new}] from [{old}] override_lines={} digest={}",
                edit.override_lines, edit.digest
            );
            ExitCode::SUCCESS
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((cmd, rest)) = args.split_first() else {
        return usage();
    };
    match cmd.as_str() {
        "check-switch-rows" => check_switch_rows(rest),
        "stamp" => stamp_cmd(rest),
        "side-reads" => match (rest.first(), rest.get(1)) {
            (Some(t), Some(k)) => {
                println!("{}", reads::reads_sides(Path::new(t), k.as_bytes()).as_str());
                ExitCode::SUCCESS
            }
            _ => usage(),
        },
        "clock" => {
            let step = match rest.first().map(String::as_str) {
                Some("rollback") => clock::Step::Rollback,
                Some(_) => clock::Step::Forward,
                None => return usage(),
            };
            let prefix = std::env::var("KIT_PREFIX").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| "kit".into());
            match clock::kit_clock(clock::now(), step, &prefix) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    println!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        "running" => {
            let out = std::process::Command::new("ps").args(["-eo", "args"]).output();
            let Ok(out) = out else {
                eprintln!("release-kit: ps failed");
                return ExitCode::from(1);
            };
            let names: Vec<&str> = rest.iter().map(String::as_str).collect();
            println!("{}", running::count(&String::from_utf8_lossy(&out.stdout), &names));
            ExitCode::SUCCESS
        }
        "conf" => {
            let Some(f) = rest.first() else { return usage() };
            match conf::read(Path::new(f)) {
                Ok(c) => {
                    println!("conf=ok keys={}", c.keys().cloned().collect::<Vec<_>>().join(","));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    println!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        "env-keys-differing" => {
            let (Some(a), Some(b)) = (rest.first(), rest.get(1)) else {
                return usage();
            };
            match (read_or_exit(a), read_or_exit(b)) {
                (Ok(a), Ok(b)) => {
                    print_lines(&env::keys_differing(&a, &b));
                    ExitCode::SUCCESS
                }
                (Err(c), _) | (_, Err(c)) => c,
            }
        }
        "switch-plan" => switch_plan(rest),
        _ => usage(),
    }
}
