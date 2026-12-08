//! The Solidity citation check: extraction, fingerprints, drift, and the command's exit code.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{fs, path::Path, process::Command};

use risex_audit::mirror::{
    Citation, ExtractError, LockEntry, Status, citations, compare, extract, fingerprint,
};

const LIB: &str = r#"
library L {
    uint256 internal constant K = 58;

    /// first overload
    function f(uint256 a) internal pure returns (uint256) {
        return a + 1;
    }

    function f(uint256 a, uint256 b) internal pure returns (uint256) {
        if (a > b) { return a - b; }
        return b - a;
    }
}
"#;

fn locked(lines: (u32, u32), name: &str) -> LockEntry {
    LockEntry {
        sol_file: "src/L.sol".into(),
        lines,
        name: name.into(),
        fingerprint: fingerprint(&extract(LIB, lines, name).unwrap()),
        rust: "crates/risex/risex-state/src/sol/l.rs::f".into(),
    }
}

#[test]
fn extracts_the_overload_at_the_cited_line() {
    let one = extract(LIB, (6, 6), "f").unwrap();
    let two = extract(LIB, (10, 10), "f").unwrap();
    assert!(one.starts_with("function f(uint256 a) internal"));
    assert!(one.ends_with("return a + 1;\n    }"));
    assert!(two.starts_with("function f(uint256 a, uint256 b)"));
    assert!(two.ends_with("return b - a;\n    }"));
}

#[test]
fn a_wrong_line_is_an_error_naming_the_item() {
    assert_eq!(
        extract(LIB, (7, 7), "f"),
        Err(ExtractError::NotAt {
            line: 7,
            name: "f".into()
        })
    );
    // `ff` is not `f`: the name is matched as a whole identifier.
    assert!(extract("function ff() {}", (1, 1), "f").is_err());
}

#[test]
fn a_constant_is_one_statement() {
    assert_eq!(
        extract(LIB, (3, 3), "K").unwrap(),
        "uint256 internal constant K = 58;"
    );
}

#[test]
fn a_range_is_its_lines() {
    assert_eq!(
        extract(LIB, (6, 8), "f").unwrap(),
        extract(LIB, (6, 6), "f").unwrap()
    );
    assert!(extract(LIB, (11, 12), "K").is_err());
}

#[test]
fn comments_and_spacing_do_not_change_the_fingerprint() {
    let text = extract(LIB, (10, 10), "f").unwrap();
    let noisy = "function f(uint256 a, uint256 b)   internal pure returns (uint256) { // why\n\
                 /* a block\n comment */ if (a > b) { return a - b; }\n\n\t return b - a;\n }";
    assert_eq!(fingerprint(&text), fingerprint(noisy));
    assert_eq!(fingerprint(&text).len(), 16);
}

#[test]
fn an_operator_changes_the_fingerprint() {
    let text = extract(LIB, (6, 6), "f").unwrap();
    assert_ne!(
        fingerprint(&text),
        fingerprint(&text.replace("a + 1", "a - 1"))
    );
}

#[test]
fn a_function_pushed_down_is_moved_not_changed() {
    let pushed = LIB.replace(
        "library L {",
        "library L {\n    uint256 constant NEW = 1;\n",
    );
    assert_eq!(
        compare(&locked((10, 10), "f"), Some(&pushed)),
        Status::Moved { line: 12 }
    );
    assert_eq!(
        compare(&locked((3, 3), "K"), Some(&pushed)),
        Status::Moved { line: 5 }
    );
    assert_eq!(compare(&locked((6, 6), "f"), Some(LIB)), Status::Unchanged);
}

#[test]
fn a_changed_function_is_changed() {
    let changed = LIB.replace("a + 1", "a - 1");
    assert_eq!(
        compare(&locked((6, 6), "f"), Some(&changed)),
        Status::Changed
    );
    // The other overload still has its text: it is not mistaken for the changed one.
    assert_eq!(
        compare(&locked((10, 10), "f"), Some(&changed)),
        Status::Unchanged
    );
}

#[test]
fn a_removed_function_is_missing() {
    let removed = "library L {\n    uint256 internal constant K = 58;\n}\n";
    assert_eq!(
        compare(&locked((6, 6), "f"), Some(removed)),
        Status::Missing
    );
    assert_eq!(compare(&locked((6, 6), "f"), None), Status::Missing);
}

const RUST: &str = "//! Mirror of `L`.\n//!\n//! @sol-file src/L.sol\n\n\
/// The first overload.\n///\n/// @sol :6 f\n#[inline]\npub fn f(a: u64) -> u64 {\n    a + 1\n}\n\n\
/// @sol src/L.sol:10 f\n/// @sol src/M.sol:3-9 `Facts`\npub const fn g() {}\n\n\
impl Position {\n    /// @sol :3 K\n    pub fn apply(&mut self) {\n        // @sol :10 f\n        let _ = 1;\n    }\n}\n";

/// A source tree with one cited file, where the command looks for it.
fn rust_tree(root: &Path) {
    let dir = root.join("crates/risex/risex-state/src/sol");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("l.rs"), RUST).unwrap();
}

/// A directory of the tree that cannot be looked at (a link to itself) is the disk's error naming it, and not a
/// subtree with no citations: the lock is written from what the walk finds, so a skipped subtree would be dropped
/// from it. The same for a scanned directory itself.
#[test]
fn a_path_that_cannot_be_looked_at_is_an_error_and_not_a_skipped_subtree() {
    let root = tempfile::tempdir().unwrap();
    rust_tree(root.path());
    let link = root.path().join("crates/risex/risex-state/src/sol/loop");
    std::os::unix::fs::symlink(&link, &link).unwrap();
    let error = citations(root.path()).unwrap_err();
    assert!(format!("{error:#}").contains("sol/loop"), "{error:#}");
    fs::remove_file(&link).unwrap();
    assert!(citations(root.path()).is_ok());
    let views = root.path().join("crates/risex/risex-views/src");
    fs::create_dir_all(views.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&views, &views).unwrap();
    let error = citations(root.path()).unwrap_err();
    assert!(
        format!("{error:#}").contains("risex-views/src"),
        "{error:#}"
    );
}

#[test]
fn citations_are_read_with_and_without_the_module_file() {
    let root = tempfile::tempdir().unwrap();
    rust_tree(root.path());
    let cite = |item: &str, sol_file: &str, lines, name: &str| Citation {
        rust_file: "crates/risex/risex-state/src/sol/l.rs".into(),
        rust_item: item.into(),
        sol_file: sol_file.into(),
        lines,
        name: name.into(),
    };
    assert_eq!(
        citations(root.path()).unwrap(),
        [
            cite("f", "src/L.sol", (6, 6), "f"),
            cite("g", "src/L.sol", (10, 10), "f"),
            cite("g", "src/M.sol", (3, 9), "Facts"),
            cite("Position::apply", "src/L.sol", (3, 3), "K"),
            // A plain comment inside a body belongs to the function around it.
            cite("Position::apply", "src/L.sol", (10, 10), "f"),
        ]
    );
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A contracts repository with `LIB` committed, and a Rust tree citing both overloads; returns the
/// pinned commit.
fn fixture(contracts: &Path, root: &Path) -> String {
    git(contracts, &["init", "-q"]);
    fs::create_dir_all(contracts.join("src")).unwrap();
    fs::write(contracts.join("src/L.sol"), LIB).unwrap();
    git(contracts, &["add", "."]);
    git(contracts, &["commit", "-q", "-m", "one"]);
    let pin = git(contracts, &["rev-parse", "HEAD"]);
    let dir = root.join("crates/risex/risex-state/src");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("l.rs"),
        "//! @sol-file src/L.sol\n\n/// @sol :6 f\npub fn one() {}\n\n/// @sol :10 f\npub fn two() {}\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("audit")).unwrap();
    fs::write(
        root.join("audit/mirror.lock"),
        format!("# risex-contracts v0 {pin}\n"),
    )
    .unwrap();
    pin
}

/// The command's exit code, stdout and stderr, with `path` as the child's `PATH` when given.
fn mirror_with(
    contracts: &Path,
    root: &Path,
    extra: &[&str],
    path: Option<&str>,
) -> (Option<i32>, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_risex-audit"));
    command
        .arg("mirror")
        .arg("--contracts")
        .arg(contracts)
        .arg("--root")
        .arg(root)
        .args(extra);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    let out = command.output().unwrap();
    (
        out.status.code(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn mirror(contracts: &Path, root: &Path, extra: &[&str]) -> (Option<i32>, String) {
    let (code, out, _) = mirror_with(contracts, root, extra, None);
    (code, out)
}

#[test]
fn the_command_fails_at_the_pin_when_the_lock_differs() {
    let (contracts, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fixture(contracts.path(), root.path());

    // An empty lock: both citations are unlocked.
    let (code, out) = mirror(contracts.path(), root.path(), &[]);
    assert_eq!(code, Some(1), "{out}");
    assert!(
        out.contains("crates/risex/risex-state/src/l.rs::one"),
        "{out}"
    );

    let (code, out) = mirror(contracts.path(), root.path(), &["--write"]);
    assert_eq!(code, Some(0), "{out}");
    let (code, out) = mirror(contracts.path(), root.path(), &[]);
    assert_eq!(code, Some(0), "{out}");

    // A citation whose line is not the start of the item.
    let file = root.path().join("crates/risex/risex-state/src/l.rs");
    fs::write(
        &file,
        fs::read_to_string(&file).unwrap().replace(":10 f", ":11 f"),
    )
    .unwrap();
    let (code, out) = mirror(contracts.path(), root.path(), &[]);
    assert_eq!(code, Some(1), "{out}");
    assert!(
        out.contains("crates/risex/risex-state/src/l.rs::two"),
        "{out}"
    );
    assert!(!out.contains("l.rs::one"), "{out}");
    // And `--write` refuses to lock it.
    let (code, _) = mirror(contracts.path(), root.path(), &["--write"]);
    assert_eq!(code, Some(1));
}

#[test]
fn the_command_reports_drift_at_another_revision() {
    let (contracts, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fixture(contracts.path(), root.path());
    assert_eq!(
        mirror(contracts.path(), root.path(), &["--write"]).0,
        Some(0)
    );

    let drifted = LIB
        .replace("library L {", "library L {\n    // a new line above")
        .replace("a + 1", "a - 1");
    fs::write(contracts.path().join("src/L.sol"), drifted).unwrap();
    git(contracts.path(), &["commit", "-q", "-am", "two"]);

    let (code, out) = mirror(contracts.path(), root.path(), &["--rev", "HEAD"]);
    assert_eq!(code, Some(1), "{out}");
    let rows: Vec<&str> = out.lines().filter(|l| l.contains("l.rs::")).collect();
    assert_eq!(rows.len(), 2, "{out}");
    assert!(
        rows[0].starts_with("changed") && rows[0].contains("l.rs::one"),
        "{out}"
    );
    assert!(
        rows[1].starts_with("moved") && rows[1].contains(":11") && rows[1].contains("l.rs::two"),
        "{out}"
    );

    // The pin still passes, and only a moved function is not a failure.
    assert_eq!(mirror(contracts.path(), root.path(), &[]).0, Some(0));
    fs::write(
        contracts.path().join("src/L.sol"),
        LIB.replace("library L {", "library L {\n"),
    )
    .unwrap();
    git(contracts.path(), &["commit", "-q", "-am", "three"]);
    let (code, out) = mirror(contracts.path(), root.path(), &["--rev", "HEAD"]);
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(
        out.lines().filter(|l| l.starts_with("moved")).count(),
        2,
        "{out}"
    );
}

#[test]
fn a_range_must_end_where_the_item_ends() {
    // `f` at line 6 ends at line 8: a range that stops short would leave the rest of it unchecked.
    assert!(extract(LIB, (6, 8), "f").is_ok());
    assert!(extract(LIB, (6, 7), "f").is_err());
    assert!(extract(LIB, (6, 9), "f").is_err());
}

#[test]
fn a_misplaced_or_malformed_citation_is_an_error() {
    for (rust, why) in [
        (
            "//! @sol-file src/L.sol\n/// @sol :6 f\npub fn a() {}\n// @sol :10 f\npub fn b() {}\n",
            "plain comment above an item",
        ),
        (
            "//! @sol-file src/L.sol\n///  @sol :6 f\npub fn a() {}\n",
            "two spaces",
        ),
        (
            "//! @sol-file src/L.sol\n///@sol :6 f\npub fn a() {}\n",
            "no space",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("crates/risex/risex-state/src");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("l.rs"), rust).unwrap();
        assert!(citations(root.path()).is_err(), "{why}");
    }
}

/// A contracts repository whose one cited file is a dependency git does not track (as Solady is: git has no such
/// file, the working tree does), named by the revision's `remappings.txt`, and a Rust tree citing it.
fn untracked_dependency(contracts: &Path, root: &Path) {
    let dep = contracts.join("dependencies/dep-1/src");
    fs::create_dir_all(&dep).unwrap();
    fs::write(dep.join("D.sol"), LIB).unwrap();
    git(contracts, &["init", "-q"]);
    fs::write(contracts.join(".gitignore"), "dependencies/\n").unwrap();
    fs::write(
        contracts.join("remappings.txt"),
        "dep/=dependencies/dep-1/\n",
    )
    .unwrap();
    git(contracts, &["add", "."]);
    git(contracts, &["commit", "-q", "-m", "one"]);
    let pin = git(contracts, &["rev-parse", "HEAD"]);
    let src = root.join("crates/risex/risex-state/src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("l.rs"),
        "//! @sol-file dependencies/dep-1/src/D.sol\n\n/// @sol :6 f\npub fn one() {}\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("audit")).unwrap();
    fs::write(
        root.join("audit/mirror.lock"),
        format!("# risex-contracts v0 {pin}\n"),
    )
    .unwrap();
}

#[test]
fn a_dependency_that_the_remappings_dropped_is_missing_at_another_revision() {
    let (contracts, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    untracked_dependency(contracts.path(), root.path());
    assert_eq!(
        mirror(contracts.path(), root.path(), &["--write"]).0,
        Some(0)
    );
    assert_eq!(
        mirror(contracts.path(), root.path(), &["--rev", "HEAD"]).0,
        Some(0)
    );

    // The next revision moves to another dependency directory; the old one is still on disk.
    fs::write(
        contracts.path().join("remappings.txt"),
        "dep/=dependencies/dep-2/\n",
    )
    .unwrap();
    git(contracts.path(), &["commit", "-q", "-am", "two"]);
    let (code, out) = mirror(contracts.path(), root.path(), &["--rev", "HEAD"]);
    assert_eq!(code, Some(1), "{out}");
    assert!(out.starts_with("missing"), "{out}");
}

/// The disk's error on the source of an untracked dependency names the file: it is not "no such file at the pin",
/// which a file that is not there gets.
#[test]
fn a_dependency_that_cannot_be_read_is_an_error_naming_it_and_not_a_missing_file() {
    let (contracts, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    untracked_dependency(contracts.path(), root.path());
    let source = contracts.path().join("dependencies/dep-1/src/D.sol");
    fs::remove_file(&source).unwrap();
    let (code, out, _) = mirror_with(contracts.path(), root.path(), &[], None);
    assert_eq!(code, Some(1));
    assert!(out.contains("no such file at the pin"), "{out}");

    std::os::unix::fs::symlink(&source, &source).unwrap();
    let (code, out, error) = mirror_with(contracts.path(), root.path(), &[], None);
    assert_eq!(code, Some(1), "{out}{error}");
    assert!(error.contains("dep-1/src/D.sol"), "{error}");
    assert!(!out.contains("no such file"), "{out}");
}

/// A `git` that cannot answer is an error naming the command, whatever the reason (no such directory, no `git` to
/// run), and "no revision" is said only of a revision the repository does not have.
#[test]
fn a_git_that_cannot_answer_is_an_error_naming_the_command_and_not_no_revision() {
    let (contracts, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fixture(contracts.path(), root.path());

    let (_, _, error) = mirror_with(contracts.path(), root.path(), &["--rev", "nosuchrev"], None);
    assert!(error.contains("no revision `nosuchrev`"), "{error}");

    let absent = contracts.path().join("absent");
    let (code, out, error) = mirror_with(&absent, root.path(), &[], None);
    assert_eq!(code, Some(1), "{out}{error}");
    assert!(
        error.contains("rev-parse") && error.contains("absent"),
        "{error}"
    );
    assert!(!error.contains("no revision"), "{error}");

    let (code, out, error) = mirror_with(contracts.path(), root.path(), &[], Some(""));
    assert_eq!(code, Some(1), "{out}{error}");
    assert!(error.contains("rev-parse"), "{error}");
    assert!(!error.contains("no revision"), "{error}");
}
