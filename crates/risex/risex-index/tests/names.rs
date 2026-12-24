//! Which accounts an event names.

use alloy::primitives::{
    Address,
    aliases::{U40, U56},
};
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as R};
use risex_index::{Named, named, registers};
use risex_state::ids::{RestingOrderId, Side};

fn names(event: &Event) -> Vec<Named> {
    let mut out = Vec::new();
    named(event, &mut out);
    out
}

const fn risex(e: R) -> Event {
    Event::Risex(e)
}

#[test]
fn an_address_field_names_the_account_and_not_the_destination() {
    let (account, to) = (Address::repeat_byte(1), Address::repeat_byte(2));
    let e = risex(R::Withdrawn(E::Withdrawn {
        account,
        to,
        ..Default::default()
    }));
    assert_eq!(names(&e), vec![Named::Address(account)]);
}

#[test]
fn a_user_id_field_names_that_user() {
    let e = risex(R::BuilderMaxFeeApproved(E::BuilderMaxFeeApproved {
        userId: 7,
        ..Default::default()
    }));
    assert_eq!(names(&e), vec![Named::User(7)]);
}

/// Contracts v0.1.31: a delisted market's settlement names the user whose position it closed; a proxy
/// upgrade names no account.
#[test]
fn a_delisted_settlement_names_its_user_and_an_upgrade_no_one() {
    let e = risex(R::DelistedPositionSettled(E::DelistedPositionSettled {
        marketId: 21,
        userId: 613,
        ..Default::default()
    }));
    assert_eq!(names(&e), vec![Named::User(613)]);
    let e = risex(R::Upgraded(E::Upgraded {
        implementation: Address::repeat_byte(3),
    }));
    assert!(names(&e).is_empty());
}

/// Contracts v0.1.32: a trusted maker's flag and scale name the user whose margin they change; a market's trading
/// halt names no account.
#[test]
fn a_makers_margin_scale_names_its_user_and_a_trading_halt_no_one() {
    let e = risex(R::SetTrustedMaker(E::SetTrustedMaker {
        userId: 54,
        trusted: true,
    }));
    assert_eq!(names(&e), vec![Named::User(54)]);
    let e = risex(R::SetMakerMarginScale(E::SetMakerMarginScale {
        userId: 54,
        scale: 500_000,
    }));
    assert_eq!(names(&e), vec![Named::User(54)]);
    let e = risex(R::TradingHaltUpdated(E::TradingHaltUpdated {
        marketId: 1,
        halted: true,
    }));
    assert!(names(&e).is_empty());
}

#[test]
fn an_order_id_names_its_owner() {
    // A wide id: bit 0 resting flag, bit 1 side, bits 2.. owner.
    let id = (5u64 << 2) | 1;
    let e = risex(R::CancelOrder(E::CancelOrder {
        orderId: U56::from(id),
        ..Default::default()
    }));
    assert_eq!(names(&e), vec![Named::User(5)]);
}

#[test]
fn a_makers_settlement_names_the_owner_of_its_resting_order() {
    let id = RestingOrderId::new(Side::Buy, 9, 3).0;
    let e = risex(R::OnSettleMakerChunk_1(E::OnSettleMakerChunk_1 {
        makerOrderId: U40::from(id),
        ..Default::default()
    }));
    assert_eq!(names(&e), vec![Named::User(9)]);
}

#[test]
fn an_event_with_two_accounts_names_both_and_a_list_names_each() {
    let (maker, taker) = (Address::repeat_byte(4), Address::repeat_byte(5));
    let e = risex(R::MatchOtcOrder(E::MatchOtcOrder {
        maker,
        taker,
        ..Default::default()
    }));
    assert_eq!(
        names(&e),
        vec![Named::Address(maker), Named::Address(taker)]
    );

    let (account, c1, c2) = (
        Address::repeat_byte(6),
        Address::repeat_byte(7),
        Address::repeat_byte(8),
    );
    let e = risex(R::ADL(E::ADL {
        account,
        counterparties: vec![c1, c2],
        ..Default::default()
    }));
    assert_eq!(
        names(&e),
        vec![
            Named::Address(account),
            Named::Address(c1),
            Named::Address(c2)
        ]
    );
}

#[test]
fn an_oracle_update_and_a_role_grant_name_nobody() {
    assert!(names(&risex(R::OracleData(E::OracleData::default()))).is_empty());
    // An access-manager member is not an exchange account.
    let e = risex(R::RoleGranted(E::RoleGranted {
        account: Address::repeat_byte(9),
        ..Default::default()
    }));
    assert!(names(&e).is_empty());
}

#[test]
fn only_the_registry_event_gives_an_address_its_user_id() {
    let account = Address::repeat_byte(1);
    let e = risex(R::AccountRegistered(E::AccountRegistered {
        account,
        userId: 42,
    }));
    assert_eq!(registers(&e), Some((account, 42)));
    let e = risex(R::Withdrawn(E::Withdrawn {
        account,
        ..Default::default()
    }));
    assert_eq!(registers(&e), None);
}
