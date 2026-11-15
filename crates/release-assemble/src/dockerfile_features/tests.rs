#![allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
use super::*;

#[test]
fn posix_paths_answer_as_node() {
    // node -p "path.posix.normalize(x)" for each x.
    for (p, want) in [
        ("", "."),
        ("/app/../x", "/x"),
        ("/..", "/"),
        ("/../a/./b/", "/a/b/"),
        ("//a//b/", "/a/b/"),
        ("a/./b/.", "a/b"),
        ("a/../..", ".."),
        ("../a/..", ".."),
        ("../../x", "../../x"),
        ("a/..", "."),
        ("a/../", "./"),
        ("./", "./"),
        ("/usr/local/bin/", "/usr/local/bin/"),
        ("/a/.../b", "/a/.../b"),
        ("/a/..b/..", "/a"),
    ] {
        assert_eq!(normalize(p), want, "normalize({p:?})");
    }
    for (a, b, want) in [
        ("/app", "./", "/app/"),
        ("/", "x", "/x"),
        ("/usr/local/bin", "", "/usr/local/bin"),
        ("", "", "."),
        ("/app", "../../etc", "/etc"),
        ("/usr/local/bin", "noevia-server", "/usr/local/bin/noevia-server"),
    ] {
        assert_eq!(join(a, b), want, "join({a:?}, {b:?})");
    }
    for (p, want) in [("/out/", "out"), ("/", ""), ("", ""), ("a/b", "b"), ("a//", "a"), ("//a", "a")] {
        assert_eq!(basename(p), want, "basename({p:?})");
    }
}

#[test]
fn copy_write_test() {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert!(writes(&s(&["/out/"]), "/usr/local/bin/", BIN));
    assert!(writes(&s(&["rogue"]), "/usr/local/", BIN));
    assert!(writes(&s(&["noevia-server"]), "/usr/", BIN));
    assert!(writes(&s(&["x"]), BIN, BIN));
    assert!(writes(&s(&["/"]), "/", BIN));
    assert!(!writes(&s(&["patched"]), "/src/target/release/noevia-server", BIN));
    assert!(!writes(&s(&["a"]), "/usr/local/bin-other/", BIN));
    // A file copy to a sibling path does not; a directory form with the same basename does.
    assert!(!writes(&s(&["noevia-server"]), "/usr/local/binx", BIN));
    assert!(writes(&s(&["/x/noevia-server", "/y/z"]), "/usr/local/bin", BIN));
    // A destination that is the binary's directory writes it whatever the source (the prefix rule comes
    // before the directory-form test).
    assert!(writes(&s(&["/x/other"]), "/usr/local/bin", BIN));
}

#[test]
fn instructions_join_continuations_and_drop_comments() {
    let ins = instructions("# RUN bogus\nRUN cargo \\\n# continued comment\n build").unwrap();
    assert_eq!(ins, vec![Instruction { kw: "RUN".into(), args: "cargo  build".into() }]);
    let ins = instructions("from\tnode:22-bookworm  AS  x\r\n\r\n  copy a b  \r\n").unwrap();
    assert_eq!(ins[0], Instruction { kw: "FROM".into(), args: "node:22-bookworm  AS  x".into() });
    assert_eq!(ins[1], Instruction { kw: "COPY".into(), args: "a b".into() });
    // A blank line ends a continuation; a final continuation is refused.
    assert_eq!(instructions("RUN a \\\n\nRUN b").unwrap().len(), 2);
    assert!(instructions("RUN a \\").is_err());
    // Escape directives anywhere refuse; a syntax directive alone does not.
    assert!(instructions("# escape=`\nFROM x").is_err());
    assert!(instructions("FROM x\n  #  ESCAPE = \\").is_err());
    assert!(instructions("# syntax=docker/dockerfile:1 escape").is_err());
    assert!(instructions("# syntax=docker/dockerfile:1\nFROM x").is_ok());
    // U+FEFF is ECMAScript white space (trim), U+0085 is not.
    let ins = instructions("\u{feff}FROM x\u{feff}").unwrap();
    assert_eq!(ins[0].args, "x");
    let ins = instructions("FROM x\u{85}").unwrap();
    assert_eq!(ins[0].args, "x\u{85}");
}

#[test]
fn shell_words_and_operators() {
    let seg = shell("cargo build && x").unwrap();
    assert_eq!(seg.len(), 2);
    assert_eq!(seg[0].after.as_deref(), Some("&&"));
    assert_eq!(seg[1].before.as_deref(), Some("&&"));
    let seg = shell("a 2>&1").unwrap();
    assert_eq!(seg[0].words.len(), 1);
    assert_eq!(seg[0].redirs, vec![Redir { v: "2>&1".into(), target: None }]);
    let seg = shell("a >> f").unwrap();
    assert_eq!(seg[0].redirs, vec![Redir { v: ">>".into(), target: Some("f".into()) }]);
    let seg = shell("a >&-").unwrap();
    assert_eq!(seg[0].redirs, vec![Redir { v: ">&-".into(), target: None }]);
    assert!(shell("a >&z").is_err());
    assert!(shell("a > ").is_err());
    assert!(shell("a > ;").is_err());
    let seg = shell("echo '$x' \"a\\\"b\" c\\ d").unwrap();
    let w = &seg[0].words;
    assert!(w[1].dollar);
    assert_eq!(w[2].v, "a\"b");
    assert!(!w[2].dollar);
    assert_eq!(w[3].v, "c d");
    let seg = shell("x $(a (b) c) `d` ${e} f*").unwrap();
    let w = &seg[0].words;
    assert_eq!(w[1].subst, vec!["a (b) c".to_string()]);
    assert_eq!(w[2].subst, vec!["d".to_string()]);
    assert!(w[3].dollar && w[3].subst.is_empty());
    assert!(w[4].glob);
    // A comment only where a word starts.
    assert!(shell("a #b").is_err());
    assert_eq!(shell("a#b").unwrap()[0].words[0].v, "a#b");
    for bad in ["'a", "\"a", "`a", "$(a", "${a", "\"a\\"] {
        assert!(shell(bad).is_err(), "{bad:?}");
    }
    assert_eq!(shell("a&b").unwrap().len(), 2);
    // An empty command has no segment at all.
    assert_eq!(shell("").unwrap().len(), 0);
}

fn cargo_of(cmd: &str) -> Result<Option<CargoBuild>, Fail> {
    let seg = shell(cmd)?;
    parse_cargo(&seg[0])
}

#[test]
fn cargo_arguments() {
    let b = cargo_of("cargo build --release --locked -p noevia-server --features a,b -F noevia-server/c")
        .unwrap()
        .unwrap();
    assert_eq!(b.features, vec!["a", "b", "noevia-server/c"]);
    assert_eq!(b.packages, vec!["noevia-server"]);
    assert_eq!(b.options, vec!["--release", "--locked"]);
    let b = cargo_of("cargo b --package=noevia-server --bin=noevia-server --no-default-features").unwrap().unwrap();
    assert!(b.no_default);
    assert_eq!(b.bins, vec!["noevia-server"]);
    assert!(cargo_of("cargo check --anything").unwrap().is_none());
    for bad in [
        "cargo",
        "cargo +nightly build",
        "cargo -v build",
        "cargo xtask",
        "cargo install --path x",
        "cargo build --release=true",
        "cargo build -p",
        "cargo build -p -q",
        "cargo build -p=noevia-server",
        "cargo build --target x",
        "cargo build --features $F",
        "cargo build --features a*",
    ] {
        assert!(cargo_of(bad).is_err(), "{bad}");
    }
    // A quoted glob character is no glob (the feature name check refuses it later).
    assert_eq!(cargo_of("cargo build --features 'a*'").unwrap().unwrap().features, vec!["a*"]);
}

#[test]
fn binary_naming_runs() {
    assert!(names_binary("cp x /usr/local/bin/"));
    assert!(names_binary("rm -rf /usr/local"));
    assert!(names_binary("ln -s /usr/local/lib x"));
    assert!(names_binary("echo noevia-server"));
    assert!(!names_binary("ls /usr/localx /usr/local_y"));
    // \b is ASCII: a non-ASCII letter after it is a boundary.
    assert!(names_binary("ls /usr/localé"));
}
