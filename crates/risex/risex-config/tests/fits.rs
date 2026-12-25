//! Whether a state was imported under a config: the eleven contracts it acts on and the collateral tokens it follows.
#![allow(clippy::unwrap_used, missing_docs)]

use std::fmt::Write;

use alloy::primitives::Address;
use risex_config::Emitters;
use risex_state::{spot::Spot, state::State};

const NAMES: [&str; 11] = [
    "perps_manager",
    "orders_manager",
    "collateral_manager",
    "collateral_limit_keeper",
    "fee_manager",
    "funding",
    "account_registry",
    "oracle",
    "stork",
    "spot_manager",
    "token_manager",
];
const USDC: Address = Address::repeat_byte(0x70);
const DAI: Address = Address::repeat_byte(0x71);

/// A config of the eleven contracts at the addresses 1 to 11 in order, `moved` putting the one of that name elsewhere,
/// and of `tokens` with their decimals.
fn config(moved: Option<(&str, Address)>, tokens: &[(Address, u8)]) -> Emitters {
    let mut text = String::from("chain_id = 4153\n[emitters]\n");
    for (name, byte) in NAMES.iter().zip(1u8..) {
        let address = match moved {
            Some((moved, to)) if moved == *name => to,
            _ => Address::repeat_byte(byte),
        };
        writeln!(text, "{name} = \"{address}\"").unwrap();
    }
    text.push_str("[tokens]\n");
    for (token, decimals) in tokens {
        writeln!(text, "\"{token}\" = {decimals}").unwrap();
    }
    Emitters::parse(&text).unwrap()
}

/// The state an import under `config` seeds: its eleven contracts and exactly its tokens.
fn imported(config: &Emitters) -> State {
    let mut state = State::new(config.contracts().unwrap());
    for (token, decimals) in config.token_decimals() {
        state.set_token_decimals(token, decimals);
    }
    state
}

#[test]
fn a_state_imported_under_a_config_fits_it() {
    let config = config(None, &[(USDC, 6), (DAI, 18)]);
    assert_eq!(config.fits(&imported(&config)), Ok(()));
}

#[test]
fn a_token_added_to_the_config_is_named() {
    let state = imported(&config(None, &[(USDC, 6)]));
    let error = config(None, &[(USDC, 6), (DAI, 18)])
        .fits(&state)
        .unwrap_err();
    assert!(error.contains(&DAI.to_string()), "{error}");
    assert!(!error.contains(&USDC.to_string()), "{error}");
}

#[test]
fn a_token_removed_from_the_config_is_named() {
    let state = imported(&config(None, &[(USDC, 6), (DAI, 18)]));
    let error = config(None, &[(USDC, 6)]).fits(&state).unwrap_err();
    assert!(error.contains(&DAI.to_string()), "{error}");
    assert!(!error.contains(&USDC.to_string()), "{error}");
}

#[test]
fn a_token_whose_decimals_changed_is_named_with_both() {
    let state = imported(&config(None, &[(USDC, 6)]));
    let error = config(None, &[(USDC, 18)]).fits(&state).unwrap_err();
    assert!(error.contains(&USDC.to_string()), "{error}");
    assert!(error.contains("18 decimals in the config"), "{error}");
    assert!(error.contains("6 in the state"), "{error}");
}

#[test]
fn a_contract_that_moved_is_named_with_both_addresses() {
    let state = imported(&config(None, &[(USDC, 6)]));
    let to = Address::repeat_byte(0x99);
    let error = config(Some(("stork", to)), &[(USDC, 6)])
        .fits(&state)
        .unwrap_err();
    assert!(error.contains("stork"), "{error}");
    assert!(error.contains(&to.to_string()), "{error}");
    assert!(
        error.contains(&Address::repeat_byte(9).to_string()),
        "{error}"
    );
    // Only the one that moved.
    assert!(!error.contains("oracle"), "{error}");
}

#[test]
fn every_difference_is_named() {
    let state = imported(&config(None, &[(USDC, 6)]));
    let error = config(
        Some(("fee_manager", Address::repeat_byte(0x98))),
        &[(DAI, 18)],
    )
    .fits(&state)
    .unwrap_err();
    for named in ["fee_manager", &USDC.to_string(), &DAI.to_string()] {
        assert!(error.contains(named), "{named} in {error}");
    }
}

/// Spot tokens are compared where the state follows spot, and only there.
#[test]
fn a_spot_token_the_state_does_not_hold_as_the_config_does_is_named() {
    let text = |tokens: &str| {
        let mut text = String::from("chain_id = 4153\n[emitters]\n");
        for (name, byte) in NAMES.iter().zip(1u8..) {
            writeln!(text, "{name} = \"{}\"", Address::repeat_byte(byte)).unwrap();
        }
        Emitters::parse(&format!("{text}[spot_tokens]\n{tokens}")).unwrap()
    };
    let config = text(&format!("\"{USDC}\" = 6\n\"{DAI}\" = 18\n"));
    let mut state = imported(&config);
    assert_eq!(config.fits(&state), Ok(()));
    state.set_spot(Some(Spot::new(config.spot_token_decimals())));
    assert_eq!(config.fits(&state), Ok(()));
    let error = text(&format!("\"{USDC}\" = 8\n")).fits(&state).unwrap_err();
    assert!(
        error.contains("8 decimals in the config's [spot_tokens]"),
        "{error}"
    );
    assert!(error.contains(&DAI.to_string()), "{error}");
}
