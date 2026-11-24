//! The import asks its storage for a whole wave of calls at a time.
#![allow(missing_docs)]

use risex_import::{
    reader::{OVERRIDE_CHUNK, OVERRIDE_CONCURRENT},
    state::CHUNK,
};

#[test]
fn the_import_asks_the_storage_for_a_full_wave_at_a_time() {
    // One `Storage::words` call of this many slots keeps every call in flight busy; fewer leaves some idle,
    // and the calls of the import's `words` helper run one after another.
    assert_eq!(CHUNK, OVERRIDE_CHUNK * OVERRIDE_CONCURRENT);
}
