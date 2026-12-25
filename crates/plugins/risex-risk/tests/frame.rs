//! The frame format of the risk plugin's ring: a round trip over generated frames, the committed bytes of each
//! kind, the limits, and what `decode` does with words that are not a frame.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use alloy::primitives::{Address, I256, U256};
use proptest::{prelude::*, test_runner::TestRunner};
use rise_feed::frame::{EncodeError, Frame, MAX_FRAME, Refused};
use rise_plugin::At;
use risex_risk::Leg;
use risex_risk::{MAX_LEGS, RING_ID, RiskItem, RiskRecord};
use risex_state::{
    gaps::Gaps,
    position::{MarginMode, Position},
};
use risex_views::MarketRow;
use risex_views::{LegInput, Unknown};
use std::cell::Cell;

type Framed = Frame<RiskItem>;

fn encode(frame: &Framed, out: &mut [u8; MAX_FRAME]) -> Result<usize, EncodeError> {
    rise_feed::frame::encode(frame, RING_ID, out)
}

fn decode(bytes: &[u8]) -> Result<Framed, Refused> {
    rise_feed::frame::decode(bytes, RING_ID)
}

fn u256() -> impl Strategy<Value = U256> {
    prop_oneof![
        Just(U256::ZERO),
        Just(U256::MAX),
        any::<[u64; 4]>().prop_map(U256::from_limbs)
    ]
}

fn i256() -> impl Strategy<Value = I256> {
    prop_oneof![
        Just(I256::MIN),
        Just(I256::MINUS_ONE),
        u256().prop_map(I256::from_raw)
    ]
}

fn mode() -> impl Strategy<Value = MarginMode> {
    prop_oneof![Just(MarginMode::Cross), Just(MarginMode::Isolated)]
}

fn unknown() -> impl Strategy<Value = Unknown> {
    prop_oneof![
        Just(Unknown::NoMark),
        Just(Unknown::NoBook),
        Just(Unknown::NoGaps),
        Just(Unknown::Projection),
        Just(Unknown::Credit)
    ]
}

fn position() -> impl Strategy<Value = Position> {
    (
        any::<i128>(),
        any::<i128>(),
        any::<i128>(),
        any::<u8>(),
        mode(),
        any::<u128>(),
    )
        .prop_map(
            |(size, quote, last_funding, leverage, margin_mode, isolated_balance)| Position {
                size,
                quote,
                last_funding,
                leverage,
                margin_mode,
                isolated_balance,
            },
        )
}

fn leg_input() -> impl Strategy<Value = LegInput> {
    (
        position(),
        i256(),
        u256(),
        u256(),
        u256(),
        any::<(u128, u128)>(),
    )
        .prop_map(
            |(position, pnl, buy, sell, order_notional, (bid, ask))| LegInput {
                position,
                pnl,
                buy,
                sell,
                order_notional,
                gaps: Gaps { bid, ask },
            },
        )
}

fn leg() -> impl Strategy<Value = Leg> {
    (
        any::<u16>(),
        mode(),
        prop_oneof![leg_input().prop_map(Ok), unknown().prop_map(Err)],
    )
        .prop_map(|(market, margin_mode, input)| Leg {
            market,
            margin_mode,
            input,
        })
}

fn record() -> impl Strategy<Value = RiskRecord> {
    let legs = prop_oneof![9 => 0..4usize, 1 => 0..=MAX_LEGS]
        .prop_flat_map(|n| prop::collection::vec(leg(), n));
    (
        any::<u32>(),
        any::<[u8; 20]>(),
        any::<bool>(),
        prop::option::of(i256()),
        any::<u32>(),
        legs,
    )
        .prop_map(
            |(user, address, active, stored, margin_scale, legs)| RiskRecord {
                user,
                address: Address::from(address),
                active,
                stored,
                margin_scale,
                legs,
            },
        )
}

fn market() -> impl Strategy<Value = MarketRow> {
    (
        any::<u16>(),
        prop::option::of(u256()),
        any::<i128>(),
        u256(),
        any::<(bool, bool)>(),
    )
        .prop_map(
            |(
                market,
                mark,
                accumulated_funding,
                maintenance_margin_factor,
                (has_book, trading_halted),
            )| MarketRow {
                market,
                mark,
                accumulated_funding,
                maintenance_margin_factor,
                has_book,
                trading_halted,
            },
        )
}

fn at() -> impl Strategy<Value = At> {
    (any::<u64>(), any::<u32>()).prop_map(|(block, tx)| At { block, tx })
}

fn frame() -> impl Strategy<Value = Framed> {
    prop_oneof![
        record().prop_map(|r| Frame::Record(RiskItem::Record(r))),
        market().prop_map(|m| Frame::Record(RiskItem::Market(m))),
        at().prop_map(Frame::Suspect),
        Just(Frame::Settled),
        Just(Frame::Reset),
        (at(), any::<u64>()).prop_map(|(at, wall_ns)| Frame::Commit { at, wall_ns }),
        Just(Frame::Lost),
    ]
}

/// The frame's bytes.
fn bytes_of(frame: &Framed) -> Vec<u8> {
    let mut out = Box::new([0u8; MAX_FRAME]);
    let n = encode(frame, &mut out).expect("fits");
    assert_eq!(n % 8, 0, "a frame is whole words");
    out[..n].to_vec()
}

#[derive(Default)]
struct Seen {
    unknown: [Cell<u32>; 5],
    modes: [Cell<u32>; 2],
    kinds: [Cell<u32>; 7],
    most_legs: Cell<usize>,
    some: Cell<u32>,
    none: Cell<u32>,
}

fn note(seen: &Seen, frame: &Framed) {
    let kind = match frame {
        Frame::Record(RiskItem::Record(r)) => {
            seen.most_legs.set(seen.most_legs.get().max(r.legs.len()));
            let cell = if r.stored.is_some() {
                &seen.some
            } else {
                &seen.none
            };
            cell.set(cell.get() + 1);
            for leg in &r.legs {
                seen.modes[leg.margin_mode as usize]
                    .set(seen.modes[leg.margin_mode as usize].get() + 1);
                if let Err(u) = leg.input {
                    let cell = &seen.unknown[u as usize];
                    cell.set(cell.get() + 1);
                }
            }
            0
        }
        Frame::Record(RiskItem::Market(_)) => 1,
        Frame::Suspect(_) => 2,
        Frame::Settled => 3,
        Frame::Reset => 4,
        Frame::Commit { .. } => 5,
        Frame::Lost => 6,
    };
    seen.kinds[kind].set(seen.kinds[kind].get() + 1);
}

#[test]
fn a_frame_decodes_to_what_was_encoded_and_the_generator_reaches_every_arm() {
    let seen = Seen::default();
    TestRunner::new(ProptestConfig::with_cases(1500))
        .run(&frame(), |f| {
            note(&seen, &f);
            let bytes = bytes_of(&f);
            prop_assert_eq!(decode(&bytes), Ok(f));
            Ok(())
        })
        .expect("round trip");
    for (name, cell) in ["NoMark", "NoBook", "NoGaps", "Projection", "Credit"]
        .iter()
        .zip(&seen.unknown)
    {
        assert!(cell.get() > 0, "Unknown::{name} never generated");
    }
    assert!(seen.modes.iter().all(|c| c.get() > 0), "both margin modes");
    assert!(seen.kinds.iter().all(|c| c.get() > 0), "every frame kind");
    assert!(
        seen.some.get() > 0 && seen.none.get() > 0,
        "stored Some and None"
    );
    assert!(seen.most_legs.get() > 100, "long records are generated");
}

#[test]
fn a_record_of_the_most_legs_fits_and_one_more_is_too_large() {
    let leg = Leg {
        market: 1,
        margin_mode: MarginMode::Cross,
        input: Err(Unknown::NoGaps),
    };
    let mut record = RiskRecord {
        user: 1,
        address: Address::ZERO,
        active: true,
        stored: None,
        margin_scale: 0,
        legs: vec![leg; MAX_LEGS],
    };
    let mut out = Box::new([0u8; MAX_FRAME]);
    let frame = Frame::Record(RiskItem::Record(record.clone()));
    let n = encode(&frame, &mut out).expect("256 legs fit");
    assert!(n <= MAX_FRAME);
    assert_eq!(
        n,
        (8 + 64 + 230 * 256usize).next_multiple_of(8),
        "header, record head and 256 legs, to whole words"
    );
    record.legs.push(record.legs[0].clone());
    assert_eq!(
        encode(&Frame::Record(RiskItem::Record(record)), &mut out),
        Err(EncodeError::TooLarge)
    );
}

const COMMIT: &str = "\
    04000000060000000acb9c01000000000700000015cd853dfe9c971700000000\
    ";
const MARKET: &str = "\
    0c00000002000000030001000040bd8b5b936b6c0000000000000000000000000000000000000000000000fbffffffff\
    ffffffffffffffffffffff0000c52ebca2b1000000000000000000000000000000000000000000000000000101000000\
    ";
const SUSPECT: &str = "\
    030000000300000009000000000000000200000000000000\
    ";
const SETTLED: &str = "\
    0100000004000000\
    ";
const RESET: &str = "\
    0100000005000000\
    ";
const LOST: &str = "\
    0100000007000000\
    ";
const RECORD: &str = "\
    43000000010000000500000011111111111111111111111111111111111111110101f9ffffffffffffffffffffffffff\
    ffffffffffffffffffffffffffffffffffff20a107000200010000000000167b0d12d114000000000000000000002064\
    aef6a25e5dffffffffffffff2a0000000000000000000000000000000a0000000000000000000000000000000000ffff\
    ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff0000c84e676dc11b00000000000000000000\
    000000000000000000000000000000002cf61a24a2290000000000000000000000000000000000000000000000000000\
    909dceda8237000000000000000000000000000000000000000000000000050000000000000000000000000000000600\
    000000000000000000000000000002000102000000000000000000000000000000000000000000000000000000000000\
    000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
    000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
    000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
    000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
    0000000000000000\
    ";

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}

fn golden(frame: &Framed, committed: &str) {
    assert_eq!(
        bytes_of(frame),
        hex(committed),
        "the layout changed: bump the version, then this"
    );
    assert_eq!(decode(&hex(committed)).as_ref(), Ok(frame));
}

#[test]
fn golden_bytes_of_every_kind() {
    golden(
        &Frame::Commit {
            at: At {
                block: 27_052_810,
                tx: 7,
            },
            wall_ns: 1_700_000_000_123_456_789,
        },
        COMMIT,
    );
    golden(
        &Frame::Record(RiskItem::Market(MarketRow {
            market: 3,
            mark: Some(U256::from(2000u64) * U256::from(10u64).pow(U256::from(18))),
            accumulated_funding: -5,
            maintenance_margin_factor: U256::from(5u64) * U256::from(10u64).pow(U256::from(16)),
            has_book: true,
            trading_halted: true,
        })),
        MARKET,
    );
    golden(&Frame::Suspect(At { block: 9, tx: 2 }), SUSPECT);
    golden(&Frame::Settled, SETTLED);
    golden(&Frame::Reset, RESET);
    golden(&Frame::Lost, LOST);
    let wad = |n: u64| U256::from(n) * U256::from(10u64).pow(U256::from(18));
    golden(
        &Frame::Record(RiskItem::Record(RiskRecord {
            user: 5,
            address: Address::from([0x11; 20]),
            active: true,
            stored: Some(I256::try_from(-7).unwrap()),
            margin_scale: 500_000,
            legs: vec![
                Leg {
                    market: 1,
                    margin_mode: MarginMode::Cross,
                    input: Ok(LegInput {
                        position: Position {
                            size: 1_500_000_000_000_000_000,
                            quote: -3000 * 10i128.pow(18),
                            last_funding: 42,
                            leverage: 10,
                            margin_mode: MarginMode::Cross,
                            isolated_balance: 0,
                        },
                        pnl: I256::MINUS_ONE,
                        buy: wad(2),
                        sell: wad(3),
                        order_notional: wad(4),
                        gaps: Gaps { bid: 5, ask: 6 },
                    }),
                },
                Leg {
                    market: 2,
                    margin_mode: MarginMode::Isolated,
                    input: Err(Unknown::NoBook),
                },
            ],
        })),
        RECORD,
    );
}

proptest! {
    /// Words that are not a frame are refused, never a panic.
    #[test]
    fn decode_of_arbitrary_bytes_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..600)) {
        let _ = decode(&bytes);
    }

    /// The same with a header that claims the right length and a kind, so the payload is parsed.
    #[test]
    fn decode_of_a_payload_of_arbitrary_bytes_never_panics(
        kind in 0u8..10,
        payload in prop::collection::vec(any::<u8>(), 0..2000),
    ) {
        let mut bytes = payload;
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        let words = u32::try_from(1 + bytes.len() / 8).unwrap();
        let mut frame = words.to_le_bytes().to_vec();
        frame.extend([kind, 0, 0, 0]);
        frame.extend(bytes);
        let _ = decode(&frame);
    }

    /// One bit of a valid frame flipped is refused, or is a different frame that encodes to those very bytes.
    #[test]
    fn a_flipped_bit_is_malformed_or_another_whole_frame(f in frame(), bit in any::<usize>()) {
        let mut bytes = bytes_of(&f);
        let bit = bit % (bytes.len() * 8);
        bytes[bit / 8] ^= 1 << (bit % 8);
        match decode(&bytes) {
            Err(Refused::Malformed | Refused::Plugin) => {}
            Ok(other) => prop_assert_eq!(bytes_of(&other), bytes),
        }
    }
}
