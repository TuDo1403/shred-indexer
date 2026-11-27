#![allow(clippy::unwrap_used)]

use std::path::Path;

use alloy::primitives::keccak256;
use risex_config::Emitters;
use risex_state::{position::Position, state::State};

use super::*;
use crate::{
    bootstrap::{BootstrapCtx, import_state},
    ctx::{ACCOUNT_REGISTRY, PERPS_MARKET, TOKEN, TRADING_ACCOUNT, key},
};
use risex_import::import::{ImportCtx, MapStorage};
use risex_layout::layout::Layout;
use risex_layout::locate::{Step, locate};
use risex_layout::roots::Roots;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

/// The verifier's seeder and the bootstrap read a position through one decoder: the same two words
/// give the same position either way.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
fn seeder_and_import_decode_a_position_identically() {
    let roots = Roots::load(Path::new(&format!("{MANIFEST}/../../audit/roots.toml"))).unwrap();
    let layout = Layout::load(Path::new(&format!(
        "{MANIFEST}/../../audit/layout/layout.json"
    )))
    .unwrap();
    let emitters =
        Emitters::load(Path::new(&format!("{MANIFEST}/../../config/mainnet.toml"))).unwrap();
    let tokens = HashMap::new();
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens).unwrap();
    let c = ctx.contracts;
    let slot =
        |namespace: &str, path: &[Step<'_>]| locate(&roots, &layout, namespace, path).unwrap().slot;
    let position = |name| {
        [
            Step::Member("tradingAccountByMarketId"),
            key(1),
            key(1),
            Step::Member("position"),
            Step::Member(name),
        ]
    };
    // Every field non-zero, the signed ones negative.
    let first = (U256::from(400) << 128) | (U256::MAX >> 128);
    let second = (U256::from(12) << 144) | (U256::from(0x0107) << 128) | (U256::MAX >> 128);
    let words = [
        (
            c.perps_manager,
            slot(TRADING_ACCOUNT, &position("size")),
            first,
        ),
        (
            c.perps_manager,
            slot(TRADING_ACCOUNT, &position("leverage")),
            second,
        ),
    ];

    let pre = PreState {
        accounts: BTreeMap::from([(
            c.perps_manager,
            Account {
                storage: words.iter().map(|(_, slot, word)| (*slot, *word)).collect(),
            },
        )]),
    };
    let mut seeder = Seeder {
        ctx: &ctx,
        pre: &pre,
        checks: Vec::new(),
        missing: Vec::new(),
    };
    let seeded = seeder.position(1, 1, true);
    assert!(seeder.missing.is_empty(), "{:?}", seeder.missing);

    // The least an import needs around the position: one user, and the one market the perps manager counts, with a quote token.
    let mut map = MapStorage(words.into_iter().map(|(c, s, w)| ((c, s), w)).collect());
    let mut put = |contract, namespace: &str, path: &[Step<'_>], word: U256| {
        map.0.insert((contract, slot(namespace, path)), word);
    };
    put(
        c.account_registry,
        ACCOUNT_REGISTRY,
        &[Step::Member("s_currentUserId")],
        U256::from(1),
    );
    put(
        c.account_registry,
        ACCOUNT_REGISTRY,
        &[Step::Member("s_packedAddresses"), key(0)],
        U256::MAX,
    );
    put(
        c.oracle,
        "risex.storage.oracles.Perps",
        &[Step::Member("maxMarketId")],
        U256::from(1),
    );
    let quote = [
        Step::Member("marketById"),
        key(1),
        Step::Member("config"),
        Step::Member("quote"),
    ];
    put(c.perps_manager, PERPS_MARKET, &quote, U256::from(1));
    put(
        c.perps_manager,
        PERPS_MARKET,
        &[Step::Member("marketCount")],
        U256::from(1),
    );
    let (state, _) = import_state(
        &mut map,
        &BootstrapCtx {
            import: ImportCtx {
                roots: &roots,
                layout: &layout,
                orders_manager: c.orders_manager,
                perps_manager: c.perps_manager,
                account_registry: c.account_registry,
            },
            contracts: c,
            tokens: &[],
            balance_slots: &[],
            relayers: &[],
        },
    )
    .unwrap();

    assert_eq!(state.position(1, 1), seeded);
    assert_eq!(
        seeded,
        Position {
            size: -1,
            quote: 400,
            last_funding: -1,
            leverage: 7,
            margin_mode: MarginMode::Isolated,
            isolated_balance: 12,
        }
    );
}

/// The limits seeder fails the transaction when the state refuses the manager's balance of a token: a balance is
/// worth nothing without the token's decimals, and a mirror that took none would compare a TVL of zero.
#[test]
fn the_limits_seeder_fails_when_the_state_refuses_a_manager_balance() {
    let roots = Roots::load(Path::new(&format!("{MANIFEST}/../../audit/roots.toml"))).unwrap();
    let layout = Layout::load(Path::new(&format!(
        "{MANIFEST}/../../audit/layout/layout.json"
    )))
    .unwrap();
    let emitters =
        Emitters::load(Path::new(&format!("{MANIFEST}/../../config/mainnet.toml"))).unwrap();
    let tokens = emitters.token_decimals();
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens).unwrap();
    let (token, mapping) = emitters.token_balance_slots()[0];
    let slot = risex_layout::locate::token_balance_slot(ctx.contracts.collateral_manager, mapping);
    let pre = PreState {
        accounts: BTreeMap::from([(
            token,
            Account {
                storage: [(slot, U256::from(5))].into_iter().collect(),
            },
        )]),
    };
    let limits = limits::Limits {
        tokens: BTreeSet::from([token]),
        ..limits::Limits::default()
    };
    let seed = |state: &mut State| {
        let mut seeder = Seeder {
            ctx: &ctx,
            pre: &pre,
            checks: Vec::new(),
            missing: Vec::new(),
        };
        limits::seed_limits(&mut seeder, &limits, state);
        seeder.missing
    };

    let mut state = State::new(ctx.contracts);
    state.set_token_decimals(token, 6);
    assert_eq!(seed(&mut state), Vec::<String>::new());

    // A state that never took the token's decimals refuses its balance.
    let missing = seed(&mut State::new(ctx.contracts));
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert!(missing[0].contains("not taken"), "{missing:?}");
}

/// Calls `f` with the context, a pre-state whose manager set of supported tokens has `root` in its root slot (and no
/// other slot), and the config's token, which the transactions of these tests list.
fn with_set<R>(root: U256, f: impl FnOnce(&VerifyCtx<'_>, &PreState, Address) -> R) -> R {
    let roots = Roots::load(Path::new(&format!("{MANIFEST}/../../audit/roots.toml"))).unwrap();
    let layout = Layout::load(Path::new(&format!(
        "{MANIFEST}/../../audit/layout/layout.json"
    )))
    .unwrap();
    let emitters =
        Emitters::load(Path::new(&format!("{MANIFEST}/../../config/mainnet.toml"))).unwrap();
    let tokens = emitters.token_decimals();
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens).unwrap();
    let path = [Step::Member("supportedTokens"), Step::Member("_spacer")];
    let set = locate(&roots, &layout, TOKEN, &path).unwrap().slot;
    // The library keeps the set at `keccak256(set ‖ 0x978aab92)`.
    let seed = [&set.to_be_bytes::<32>()[..], &[0x97, 0x8a, 0xab, 0x92]].concat();
    let root_slot = U256::from_be_bytes(keccak256(seed).0);
    let pre = PreState {
        accounts: BTreeMap::from([(
            ctx.contracts.collateral_manager,
            Account {
                storage: [(root_slot, root)].into_iter().collect(),
            },
        )]),
    };
    f(&ctx, &pre, emitters.token_balance_slots()[0].0)
}

/// A set's word for one value, in the high 160 bits.
fn held(value: Address) -> U256 {
    U256::from_be_slice(value.as_slice()) << 96
}

/// Seeds a transaction that lists the config's token and answers the seeder's errors and the flag the state took.
/// `decimals`: whether the state holds the token's decimals.
fn list_token(root: U256, decimals: bool) -> (Vec<String>, Option<bool>) {
    with_set(root, |ctx, pre, token| {
        let mut seeder = Seeder {
            ctx,
            pre,
            checks: Vec::new(),
            missing: Vec::new(),
        };
        let limits = limits::Limits {
            listed: BTreeSet::from([token]),
            ..limits::Limits::default()
        };
        let mut state = State::new(ctx.contracts);
        if decimals {
            state.set_token_decimals(token, 6);
        }
        limits::seed_limits(&mut seeder, &limits, &mut state);
        (seeder.missing, state.token_supported(&token))
    })
}

/// A set that once held more than three tokens keeps their values in slots past the root, which a pre-state holds
/// only if the transaction read them: the seeder says so, and does not list a partial set.
#[test]
fn a_token_set_in_large_mode_is_refused_not_listed_partially() {
    // Four values: twice the length plus one in the low bits, the first value above them. The config's token is the
    // second value, in a slot the pre-state lacks.
    let (missing, _) = list_token(held(Address::repeat_byte(0xa)) | U256::from(9), true);
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert!(missing[0].contains("large mode"), "{missing:?}");

    // The same listing in a small set of one is answered.
    let (token, _) = with_set(U256::ZERO, |_, _, token| (token, ()));
    let (missing, flag) = list_token(held(token), true);
    assert_eq!(missing, Vec::<String>::new());
    assert_eq!(flag, Some(true));
}

/// A length word no set has is a layout that does not match the deployment, and the error says so.
#[test]
fn a_length_no_set_has_is_its_own_error() {
    let (missing, _) = list_token(held(Address::repeat_byte(0xa)) | U256::from(4_001), true);
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert!(missing[0].contains("disagree"), "{missing:?}");
    assert!(!missing[0].contains("no location"), "{missing:?}");
}

/// After the transaction a set in large mode is not checked, and the mismatch says why.
#[test]
fn the_listing_check_says_why_it_cannot_check_a_set_in_large_mode() {
    with_set(
        held(Address::repeat_byte(0xa)) | U256::from(9),
        |ctx, pre, token| {
            let seeder = Seeder {
                ctx,
                pre,
                checks: Vec::new(),
                missing: Vec::new(),
            };
            let limits = limits::Limits {
                listed: BTreeSet::from([token]),
                ..limits::Limits::default()
            };
            let (compared, found) = limits::check_listings(
                &seeder,
                &limits,
                &PrestateDiff::default(),
                &State::new(ctx.contracts),
                B256::ZERO,
            );
            assert_eq!(compared, 0);
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].expected.contains("large mode"), "{found:?}");
        },
    );
}

/// The limits seeder fails the transaction when the state refuses a token's supported flag, as it does a manager
/// balance: the state takes the flag only of a token it holds decimals of.
#[test]
fn the_limits_seeder_fails_when_the_state_refuses_a_supported_flag() {
    let (token, _) = with_set(U256::ZERO, |_, _, token| (token, ()));
    let (missing, flag) = list_token(held(token), false);
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert!(missing[0].contains("not taken"), "{missing:?}");
    assert_eq!(flag, None);
}
