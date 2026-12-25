//! `encode` allocates nothing: counted with a global allocator in this process, which has no other test.
#![allow(clippy::expect_used, unsafe_code)]

use alloy::primitives::Address;
use rise_feed::frame::{Frame, MAX_FRAME, encode};
use rise_plugin::At;
use risex_risk::Leg;
use risex_risk::{MAX_LEGS, RING_ID, RiskItem, RiskRecord};
use risex_state::position::MarginMode;
use risex_views::Unknown;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

static ALLOCS: AtomicU64 = AtomicU64::new(0);

struct Counting;

// SAFETY: every method forwards to `System` with the arguments it was given; the counter is an atomic.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

#[test]
fn encode_allocates_nothing() {
    let record = Frame::Record(RiskItem::Record(RiskRecord {
        user: 1,
        address: Address::ZERO,
        active: true,
        stored: None,
        margin_scale: 0,
        legs: vec![
            Leg {
                market: 1,
                margin_mode: MarginMode::Cross,
                input: Err(Unknown::NoBook),
            };
            MAX_LEGS
        ],
    }));
    let commit: Frame<RiskItem> = Frame::Commit {
        at: At { block: 1, tx: 2 },
        wall_ns: 3,
    };
    let mut out = Box::new([0u8; MAX_FRAME]);
    let before = ALLOCS.load(Relaxed);
    for frame in [&record, &commit, &Frame::Lost, &Frame::Reset] {
        encode(frame, RING_ID, &mut out).expect("fits");
    }
    assert_eq!(ALLOCS.load(Relaxed), before);
}
