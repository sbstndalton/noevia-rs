//! `kit_running <name...>`: how many shell processes run one of these kit scripts, read from
//! `ps -eo args` output: the shell's script argument (its first argument that is not an option;
//! never a `-c` command string) has one of these base names.

fn fields(l: &str) -> Vec<&str> {
    l.split([' ', '\t']).filter(|f| !f.is_empty()).collect()
}

/// `$1 ~ /(^|\/)(ba|da)?sh$/`
fn is_shell(f: &str) -> bool {
    let b = f.rsplit('/').next().unwrap_or(f);
    matches!(b, "sh" | "bash" | "dash")
}

/// The count over `ps -eo args` text (its header line never counts).
pub fn count(ps_args: &str, names: &[&str]) -> usize {
    let joined = format!(" {} ", names.join(" "));
    let mut n = 0;
    for l in ps_args.lines() {
        let f = fields(l);
        let Some(first) = f.first() else { continue };
        if !is_shell(first) {
            continue;
        }
        let mut i = 1;
        let mut skip = false;
        while let Some(a) = f.get(i) {
            if *a == "-c" {
                skip = true;
                break;
            }
            if matches!(*a, "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file") {
                i += 2;
                continue;
            }
            if !(a.starts_with('-') || a.starts_with('+')) {
                break;
            }
            i += 1;
        }
        if skip {
            continue;
        }
        let Some(arg) = f.get(i) else { continue };
        let b = arg.rsplit('/').next().unwrap_or(arg);
        if joined.contains(&format!(" {b} ")) {
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_scripts_not_mentions() {
        let ps = "COMMAND\n/bin/bash ./rollback-web.sh x\nbash -o pipefail -e /k/cutover.sh\nvim cutover.sh\nbash -c cutover.sh\nsh\n/usr/bin/zsh cutover.sh\nbash -o\n/bin/dash /x/backup-diary.sh\n";
        assert_eq!(count(ps, &["cutover.sh", "rollback-web.sh", "backup-diary.sh"]), 3);
        assert_eq!(count(ps, &["nothing.sh"]), 0);
    }
}
