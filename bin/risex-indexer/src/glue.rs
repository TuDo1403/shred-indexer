//! What the binary knows of RISEx that the engine asks its dapp for.

use risex_state::state::State;

/// The markets `state` holds and those among them with no mark at the state's time: a feed older than its
/// maximum age, or never seeded. A loop over tens of markets, made at the tick.
pub fn marks(state: &State) -> (u32, u32) {
    let (mut markets, mut without) = (0, 0);
    for (id, _) in state.markets() {
        markets += 1;
        without += u32::from(state.prices(id).is_none());
    }
    (markets, without)
}

/// Whether the account owes more than it holds: its Cross balance, or an Isolated position's own balance, is
/// below zero. Settled collateral alone is not the test: it is below zero for a healthy account whose open
/// positions' unsettled value covers it. `None` when the balances are unknown.
pub fn below_zero(view: &risex_views::AccountView) -> Option<bool> {
    let balances = view.balances?;
    Some(
        balances.cross_balance.is_negative()
            || view
                .markets
                .iter()
                .any(|leg| leg.isolated.is_some_and(|own| own.balance.is_negative())),
    )
}

/// Accounts of `state` that are [`below_zero`], and accounts whose risk facts are unknown.
/// One pass over every account (`risex_views::sweep`): it runs where a copy of the state is already being
/// written, never on either loop.
pub fn check_accounts(state: &State) -> (u64, u64) {
    let (mut negative, mut unknown) = (0, 0);
    for view in risex_views::sweep(state) {
        match below_zero(&view) {
            Some(below) => negative += u64::from(below),
            None => unknown += 1,
        }
    }
    (negative, unknown)
}
