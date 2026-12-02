//! Checks the `@sol` citations of the reducer and the views against a contracts checkout.
//!
//! A citation is one comment line, `/// @sol <file>:<line> <name>`, above the Rust item that reproduces
//! the Solidity item declared at that line (`<file>` may be left out under a `//! @sol-file <file>`
//! module header; `<line>` may be a range `a-b`). The lock file holds a fingerprint of every cited
//! Solidity text at the pinned revision. At the pin the command proves that every citation points at
//! what it names; at another revision it lists what moved, changed or disappeared, with the Rust item
//! to read again.

use std::{
    collections::{HashMap, hash_map::Entry},
    fmt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use alloy::primitives::keccak256;
use clap::Args;
use eyre::{WrapErr, bail, eyre};

/// The directories scanned for citations, relative to the repository root.
const SCANNED: [&str; 2] = [
    "crates/risex/risex-state/src",
    "crates/risex/risex-views/src",
];

/// The lock file, relative to the repository root.
const LOCK: &str = "audit/mirror.lock";

/// The words that declare a Solidity item: the cited name must directly follow one of them.
const DECLARES: [&str; 11] = [
    "function",
    "constant",
    "immutable",
    "struct",
    "enum",
    "event",
    "error",
    "modifier",
    "library",
    "contract",
    "interface",
];

/// Arguments of `risex-audit mirror`.
#[derive(Debug, Args)]
pub struct MirrorArgs {
    /// The contracts checkout. It is only read, through `git show`.
    #[arg(long)]
    pub contracts: PathBuf,
    /// The revision to compare with. Defaults to the lock's pinned commit.
    #[arg(long)]
    pub rev: Option<String>,
    /// Rewrite the lock from the citations. Only at the pinned revision.
    #[arg(long)]
    pub write: bool,
    /// The indexer repository root.
    #[arg(long, default_value = ".")]
    pub root: PathBuf,
}

/// One `@sol` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Citation {
    /// The Rust file, relative to the repository root.
    pub rust_file: String,
    /// The Rust item the comment belongs to (`Type::method` inside an `impl`).
    pub rust_item: String,
    /// The Solidity file, relative to the contracts root.
    pub sol_file: String,
    /// The cited lines, 1-based and inclusive; equal for a single line.
    pub lines: (u32, u32),
    /// The Solidity identifier.
    pub name: String,
}

/// Why a citation does not extract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractError {
    /// The cited line does not declare the name.
    NotAt {
        /// The first cited line.
        line: u32,
        /// The cited name.
        name: String,
    },
    /// A cited range `a-b` does not end where the item that starts at `a` ends.
    EndsAt {
        /// The first cited line.
        line: u32,
        /// The cited name.
        name: String,
        /// The line the item ends at.
        end: u32,
    },
    /// The item that starts at the cited line never ends.
    Unterminated {
        /// The first cited line.
        line: u32,
    },
}

impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAt { line, name } => write!(f, "line {line} does not declare `{name}`"),
            Self::EndsAt { line, name, end } => {
                write!(
                    f,
                    "`{name}` at line {line} ends at line {end}, not where the range says"
                )
            }
            Self::Unterminated { line } => write!(f, "the item at line {line} does not end"),
        }
    }
}

/// One line of the lock file. Ordered as the file is sorted.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LockEntry {
    /// The Solidity file.
    pub sol_file: String,
    /// The cited lines at the pin.
    pub lines: (u32, u32),
    /// The Solidity identifier.
    pub name: String,
    /// [`fingerprint`] of the cited text at the pin.
    pub fingerprint: String,
    /// `<rust_file>::<rust_item>`.
    pub rust: String,
}

/// What became of a locked item at a revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The same text at the same line.
    Unchanged,
    /// The same text, now starting at `line`.
    Moved {
        /// The new first line.
        line: u32,
    },
    /// The name is still in the file, with no item that has the locked text.
    Changed,
    /// The file or the name is gone.
    Missing,
}

/// `source` with every comment blanked to spaces (newlines kept), so offsets and line numbers hold.
/// With `strings`, the contents of string literals are blanked too: a brace inside one is not code.
fn mask(source: &str, strings: bool) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for b in &mut out[from..to] {
            // Only ASCII is overwritten one byte for one byte; a multi-byte character becomes spaces.
            if *b != b'\n' {
                *b = b' ';
            }
        }
    };
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        if rest.starts_with(b"//") {
            let end = rest
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |n| i + n);
            blank(&mut out, i, end);
            i = end;
        } else if rest.starts_with(b"/*") {
            let end = source[i + 2..]
                .find("*/")
                .map_or(bytes.len(), |n| i + 2 + n + 2);
            blank(&mut out, i, end);
            i = end;
        } else if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            let mut end = i + 1;
            while end < bytes.len() && bytes[end] != quote {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            let end = end.min(bytes.len());
            if strings {
                blank(&mut out, i + 1, end);
            }
            i = end + 1;
        } else {
            i += 1;
        }
    }
    // Blanking replaced whole characters by ASCII spaces, so this is still UTF-8.
    String::from_utf8_lossy(&out).into_owned()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .filter(|word| !word.is_empty())
}

/// Whether `line` declares `name`: `function name`, `constant name`, `struct name`, ...
fn declares(line: &str, name: &str) -> bool {
    let mut previous = "";
    for word in words(line) {
        if word == name && DECLARES.contains(&previous) {
            return true;
        }
        previous = word;
    }
    false
}

/// The Solidity text a citation points at: for a single line, the item declared there, up to the brace
/// that closes it or the `;` that ends it; for a range, those lines. The first line must declare `name`.
pub fn extract(source: &str, lines: (u32, u32), name: &str) -> Result<String, ExtractError> {
    let not_at = || ExtractError::NotAt {
        line: lines.0,
        name: name.to_owned(),
    };
    let code = mask(source, true);
    let mut starts = vec![0];
    starts.extend(code.match_indices('\n').map(|(i, _)| i + 1));
    let line_start = |line: u32| {
        (line as usize)
            .checked_sub(1)
            .and_then(|i| starts.get(i).copied())
    };
    let start = line_start(lines.0).ok_or_else(not_at)?;
    let first_end = line_start(lines.0 + 1).unwrap_or(code.len());
    if lines.1 < lines.0 || !declares(&code[start..first_end], name) {
        return Err(not_at());
    }
    let mut depth = 0u32;
    for (i, b) in code.bytes().enumerate().skip(start) {
        let ends = match b {
            b'{' => {
                depth += 1;
                false
            }
            b'}' if depth <= 1 => true,
            b'}' => {
                depth -= 1;
                false
            }
            b';' => depth == 0,
            _ => false,
        };
        if ends {
            // A range `a-b` states where the item ends too, so a change below `b` cannot hide.
            let end_line = code[..=i].matches('\n').count() + 1;
            if lines.1 != lines.0 && end_line != lines.1 as usize {
                return Err(ExtractError::EndsAt {
                    line: lines.0,
                    name: name.to_owned(),
                    end: u32::try_from(end_line).unwrap_or(u32::MAX),
                });
            }
            return Ok(source[start..=i].trim().to_owned());
        }
    }
    Err(ExtractError::Unterminated { line: lines.0 })
}

/// The first 16 hex digits of the Keccak-256 of `text` without comments and with every run of
/// whitespace collapsed to one space.
pub fn fingerprint(text: &str) -> String {
    let code = mask(text, false);
    let collapsed = code.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut hex = keccak256(collapsed.as_bytes()).to_string();
    hex.replace_range(..2, ""); // "0x"
    hex.truncate(16);
    hex
}

/// What became of `locked` in its file's text at a revision (`None`: the file is gone).
pub fn compare(locked: &LockEntry, source_at_rev: Option<&str>) -> Status {
    let Some(source) = source_at_rev else {
        return Status::Missing;
    };
    let matches = |line: u32| {
        let lines = (line, line + (locked.lines.1 - locked.lines.0));
        extract(source, lines, &locked.name)
            .is_ok_and(|text| fingerprint(&text) == locked.fingerprint)
    };
    if matches(locked.lines.0) {
        return Status::Unchanged;
    }
    let count = u32::try_from(source.lines().count()).unwrap_or(u32::MAX);
    let mut same = (1..=count).filter(|&line| matches(line));
    match (same.next(), same.next()) {
        (Some(line), None) => Status::Moved { line },
        _ if words(&mask(source, true)).any(|word| word == locked.name) => Status::Changed,
        _ => Status::Missing,
    }
}

/// The name of the Rust item `line` declares, if it declares one.
fn item_name(line: &str) -> Option<&str> {
    let mut words = words(line).peekable();
    while let Some(word) = words.next() {
        match word {
            "pub" | "crate" | "super" | "async" | "unsafe" => {}
            "const" if matches!(words.peek(), Some(&("fn" | "unsafe" | "async"))) => {}
            "static" if words.peek() == Some(&"mut") => {}
            "fn" | "const" | "static" | "struct" | "enum" | "type" => return words.next(),
            _ => return None,
        }
    }
    None
}

/// The type an `impl` line is for.
fn impl_type(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("impl")?;
    let rest = rest.split_once(" for ").map_or(rest, |(_, ty)| ty);
    // `impl<T> Type<T>`: the generics of the impl are a word list that ends at the first `>`.
    let rest = match rest.strip_prefix('<') {
        Some(generic) => generic.split_once('>')?.1,
        None => rest,
    };
    words(rest).next()
}

fn parse_lines(text: &str) -> Option<(u32, u32)> {
    let (a, b) = text.split_once('-').unwrap_or((text, text));
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// Whether `path` is a directory, following links as `Path::is_dir` does. Nothing found is "no"; any other error of
/// looking is the disk's, naming the path: a subtree skipped on it would drop its citations from the lock.
fn is_dir(path: &Path) -> eyre::Result<bool> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(meta.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).wrap_err_with(|| path.display().to_string()),
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> eyre::Result<()> {
    for entry in std::fs::read_dir(dir).wrap_err_with(|| dir.display().to_string())? {
        let path = entry?.path();
        if is_dir(&path)? {
            rust_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// Every `@sol` line under the scanned directories of the repository at `root`, in file order.
///
/// A doc comment (`/// @sol`) belongs to the next `fn`, `const`, `static`, `struct`, `enum` or `type`;
/// a plain comment (`// @sol`) inside a body belongs to the item declared last before it.
pub fn citations(root: &Path) -> eyre::Result<Vec<Citation>> {
    let mut files = Vec::new();
    for dir in SCANNED {
        if is_dir(&root.join(dir))? {
            rust_files(&root.join(dir), &mut files)?;
        }
    }
    files.sort();
    let mut out = Vec::new();
    for path in files {
        let rust_file = path.strip_prefix(root)?.to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&path)?;
        let mut module_file = None;
        let mut pending: Vec<Citation> = Vec::new();
        let (mut impl_of, mut current) = (None, None::<String>);
        for (n, line) in text.lines().enumerate() {
            let at = || format!("{rust_file}:{}", n + 1);
            let trimmed = line.trim_start();
            let indented = trimmed.len() < line.len();
            if let Some(file) = trimmed.strip_prefix("//! @sol-file ") {
                module_file = Some(file.trim().to_owned());
            } else if let Some(spec) = trimmed
                .strip_prefix("/// @sol ")
                .or_else(|| trimmed.strip_prefix("// @sol "))
            {
                let (location, name) = spec
                    .trim()
                    .split_once(' ')
                    .ok_or_else(|| eyre!("{}: `@sol` needs a location and a name", at()))?;
                let (file, lines) = location
                    .rsplit_once(':')
                    .ok_or_else(|| eyre!("{}: no `:<line>` in `{location}`", at()))?;
                let sol_file = match (file, &module_file) {
                    ("", Some(file)) => file.clone(),
                    ("", None) => bail!("{}: no file, and the module has no `@sol-file`", at()),
                    (file, _) => file.to_owned(),
                };
                let citation = Citation {
                    rust_file: rust_file.clone(),
                    rust_item: String::new(),
                    sol_file,
                    lines: parse_lines(lines)
                        .ok_or_else(|| eyre!("{}: bad lines `{lines}`", at()))?,
                    // Backticks keep rustdoc lints quiet about a name such as `BPS_DENOMINATOR`.
                    name: name.trim().trim_matches('`').to_owned(),
                };
                if trimmed.starts_with("///") {
                    pending.push(citation);
                } else if !indented {
                    // Above an item it would silently belong to the item before it.
                    bail!(
                        "{}: `// @sol` is for inside a body; above an item write `/// @sol`",
                        at()
                    );
                } else {
                    let rust_item = current
                        .clone()
                        .ok_or_else(|| eyre!("{}: `// @sol` before any item", at()))?;
                    out.push(Citation {
                        rust_item,
                        ..citation
                    });
                }
            } else if trimmed.starts_with("//")
                && trimmed
                    .trim_start_matches(['/', '!'])
                    .trim_start()
                    .starts_with("@sol")
            {
                bail!(
                    "{}: not a citation (`/// @sol <file>:<line> <name>`, one space)",
                    at()
                );
            } else if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("#[") {
            } else if let Some(name) = item_name(trimmed) {
                let item = match impl_of {
                    Some(ty) if indented => format!("{ty}::{name}"),
                    _ => name.to_owned(),
                };
                out.extend(pending.drain(..).map(|citation| Citation {
                    rust_item: item.clone(),
                    ..citation
                }));
                current = Some(item);
            } else if !pending.is_empty() {
                bail!(
                    "{}: the `@sol` lines above are not followed by an item",
                    at()
                );
            } else if !indented {
                impl_of = impl_type(line);
            }
        }
    }
    Ok(out)
}

/// The lock file: the pinned commit and its entries.
struct Lock {
    header: String,
    entries: Vec<LockEntry>,
}

impl Lock {
    fn read(path: &Path) -> eyre::Result<Self> {
        let text = std::fs::read_to_string(path).wrap_err_with(|| path.display().to_string())?;
        let mut lines = text.lines();
        let header = lines
            .next()
            .filter(|line| line.starts_with("# "))
            .ok_or_else(|| {
                eyre!(
                    "{}: no `# <repository> <tag> <commit>` header",
                    path.display()
                )
            })?
            .to_owned();
        let entries = lines
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let bad = || eyre!("{}: bad entry `{line}`", path.display());
                let [location, name, fingerprint, rust] = line
                    .split(' ')
                    .collect::<Vec<_>>()
                    .try_into()
                    .map_err(|_| bad())?;
                let (sol_file, lines) = location.rsplit_once(':').ok_or_else(bad)?;
                Ok(LockEntry {
                    sol_file: sol_file.to_owned(),
                    lines: parse_lines(lines).ok_or_else(bad)?,
                    name: name.to_owned(),
                    fingerprint: fingerprint.to_owned(),
                    rust: rust.to_owned(),
                })
            })
            .collect::<eyre::Result<_>>()?;
        Ok(Self { header, entries })
    }

    /// The pinned commit: the last word of the header.
    fn commit(&self) -> &str {
        self.header.rsplit(' ').next().unwrap_or_default()
    }

    fn write(&self, path: &Path) -> eyre::Result<()> {
        let mut text = format!("{}\n", self.header);
        for entry in &self.entries {
            text.push_str(&format!(
                "{} {} {} {}\n",
                location(entry),
                entry.name,
                entry.fingerprint,
                entry.rust
            ));
        }
        Ok(std::fs::write(path, text)?)
    }
}

fn location(entry: &LockEntry) -> String {
    let (a, b) = entry.lines;
    if a == b {
        format!("{}:{a}", entry.sol_file)
    } else {
        format!("{}:{a}-{b}", entry.sol_file)
    }
}

/// The Solidity files of one revision, each read once.
struct Sources<'a> {
    contracts: &'a Path,
    rev: &'a str,
    files: HashMap<String, Option<String>>,
}

impl Sources<'_> {
    /// The file at the revision, `None` when there is none there; an error when it could not be told.
    fn get(&mut self, file: &str) -> eyre::Result<Option<&str>> {
        let text = match self.files.entry(file.to_owned()) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => new.insert(read(self.contracts, self.rev, file)?),
        };
        Ok(text.as_deref())
    }
}

/// `git show <rev>:<file>`; a dependency git does not track is read from disk, but only while the revision's
/// `remappings.txt` still names its directory: after a bump the old copy is still on disk.
fn read(contracts: &Path, rev: &str, file: &str) -> eyre::Result<Option<String>> {
    if let Some(text) = show(contracts, &format!("{rev}:{file}"))? {
        return Ok(Some(text));
    }
    let Some(dir) = file
        .strip_prefix("dependencies/")
        .and_then(|rest| rest.split('/').next())
    else {
        return Ok(None);
    };
    let Some(remappings) = show(contracts, &format!("{rev}:remappings.txt"))? else {
        return Ok(None);
    };
    let named = remappings.lines().any(|line| {
        line.split('=')
            .nth(1)
            .is_some_and(|to| to.starts_with(&format!("dependencies/{dir}/")))
    });
    if !named {
        return Ok(None);
    }
    let path = contracts.join(file);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).wrap_err_with(|| path.display().to_string()),
    }
}

/// `git -C <dir> <args>`; an error naming the command when `git` cannot run.
fn git(dir: &Path, args: &[&str]) -> eyre::Result<Output> {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .wrap_err_with(|| format!("cannot run {}", command(dir, args)))
}

/// The command as it is said in an error.
fn command(dir: &Path, args: &[&str]) -> String {
    format!("`git -C {} {}`", dir.display(), args.join(" "))
}

/// What `git rev-parse --verify --quiet <spec>` prints: `None` when `spec` names nothing, which is the one thing
/// that exits 1 (silently); any other failure (`dir` is no repository, no such directory) is an error.
fn rev_parse(dir: &Path, spec: &str) -> eyre::Result<Option<String>> {
    let args = ["rev-parse", "--verify", "--quiet", spec];
    let out = git(dir, &args)?;
    match out.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned())),
        Some(1) => Ok(None),
        _ => bail!("{} {}: {}", command(dir, &args), out.status, stderr(&out)),
    }
}

/// `git show <spec>`; `None` when `spec` names nothing. `git show` exits 128 for every failure, so a failure is
/// told from "nothing there" by `rev_parse`.
fn show(dir: &Path, spec: &str) -> eyre::Result<Option<String>> {
    let args = ["show", spec];
    let out = git(dir, &args)?;
    if out.status.success() {
        return Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()));
    }
    match rev_parse(dir, spec)? {
        None => Ok(None),
        Some(_) => bail!("{} {}: {}", command(dir, &args), out.status, stderr(&out)),
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).trim().to_owned()
}

/// Runs the check and prints one row per finding; `false` when it did not pass.
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
pub fn run(args: &MirrorArgs) -> eyre::Result<bool> {
    let lock_path = args.root.join(LOCK);
    let mut lock = Lock::read(&lock_path)?;
    let rev = args
        .rev
        .as_deref()
        .unwrap_or_else(|| lock.commit())
        .to_owned();
    let resolve = |rev: &str| {
        rev_parse(&args.contracts, &format!("{rev}^{{commit}}"))?
            .ok_or_else(|| eyre!("{}: no revision `{rev}`", args.contracts.display()))
    };
    let at_pin = resolve(&rev)? == resolve(lock.commit())?;
    let mut sources = Sources {
        contracts: &args.contracts,
        rev: &rev,
        files: HashMap::new(),
    };

    if !at_pin {
        if args.write {
            bail!(
                "--write locks the pinned revision only; change the lock's header to move the pin"
            );
        }
        let (mut moved, mut failed) = (0, 0);
        for entry in &lock.entries {
            let at = format!("{} {}", location(entry), entry.name);
            match compare(entry, sources.get(&entry.sol_file)?) {
                Status::Unchanged => continue,
                Status::Moved { line } => {
                    moved += 1;
                    println!("moved    {at} -> :{line}  read {}", entry.rust);
                }
                Status::Changed => {
                    failed += 1;
                    println!("changed  {at}  read {}", entry.rust);
                }
                Status::Missing => {
                    failed += 1;
                    println!("missing  {at}  read {}", entry.rust);
                }
            }
        }
        println!(
            "{} locked at {}, against {rev}: {failed} changed or missing, {moved} moved",
            lock.entries.len(),
            lock.commit()
        );
        return Ok(failed == 0);
    }

    let (mut entries, mut failed) = (Vec::new(), 0);
    for citation in citations(&args.root)? {
        let rust = format!("{}::{}", citation.rust_file, citation.rust_item);
        let at = format!(
            "{}:{} {}",
            citation.sol_file, citation.lines.0, citation.name
        );
        let text = match sources.get(&citation.sol_file)? {
            Some(source) => {
                extract(source, citation.lines, &citation.name).map_err(|e| e.to_string())
            }
            None => Err("no such file at the pin".to_owned()),
        };
        match text {
            Ok(text) => entries.push(LockEntry {
                sol_file: citation.sol_file,
                lines: citation.lines,
                name: citation.name,
                fingerprint: fingerprint(&text),
                rust,
            }),
            Err(why) => {
                failed += 1;
                println!("bad      {at}: {why}  in {rust}");
            }
        }
    }
    entries.sort();
    entries.dedup();
    if args.write {
        if failed == 0 {
            lock.entries = entries;
            lock.write(&lock_path)?;
            println!(
                "locked {} citations at {}",
                lock.entries.len(),
                lock.commit()
            );
        }
        return Ok(failed == 0);
    }
    for entry in entries.iter().filter(|entry| !lock.entries.contains(entry)) {
        failed += 1;
        println!(
            "unlocked {} {}  in {}",
            location(entry),
            entry.name,
            entry.rust
        );
    }
    for entry in lock.entries.iter().filter(|entry| !entries.contains(entry)) {
        failed += 1;
        println!(
            "stale    {} {}  locked for {}",
            location(entry),
            entry.name,
            entry.rust
        );
    }
    println!(
        "{} citations at {}: {failed} do not hold",
        entries.len(),
        lock.commit()
    );
    Ok(failed == 0)
}
