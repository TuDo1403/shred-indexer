//! The `SOURCE` file beside a layout, which names the release it was generated from.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::LAYOUT_JSON;
use risex_layout::layout::Layout;

/// A `SOURCE` beside the layout that cannot be read is the disk's error, naming it: it is not "no SOURCE beside them",
/// which the import guard would give as the reason for refusing a layout of no known release.
#[test]
fn a_source_that_cannot_be_read_is_an_error_naming_it_and_not_no_source() {
    // A directory of this test's own under the target directory, removed at the end. The process id is in its name so
    // that two runs over one target directory do not share it; the removal before is for a cut-off run's process id
    // that a later run was given again.
    let name = format!("layout-source-unreadable-{}", std::process::id());
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(LAYOUT_JSON, dir.join("layout.json")).unwrap();
    // A directory reads with EISDIR, which is not "not found".
    std::fs::create_dir(dir.join("SOURCE")).unwrap();
    let loaded = Layout::load(&dir.join("layout.json"));
    std::fs::remove_dir_all(&dir).unwrap();
    let error = loaded.unwrap_err();
    let said = format!("{error:#}");
    assert!(said.contains("SOURCE"), "{said}");
    assert!(!said.contains("no SOURCE"), "{said}");
    let kind = error
        .root_cause()
        .downcast_ref::<std::io::Error>()
        .map(std::io::Error::kind);
    assert!(
        kind.is_some_and(|kind| kind != std::io::ErrorKind::NotFound),
        "{said}"
    );
}
