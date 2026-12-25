//! The rows: each invariant, and the function that answers it for one owner.

use risex_state::state::State;
use risex_views::account_view;

use crate::{Cost, Kind, Level, Owner, Rule, Verdict};

/// Every rule, in the order a pass reports them.
pub const RULES: &[Rule] = &[Rule {
    id: "account.equity_not_negative",
    alert: "account_equity_not_negative",
    level: Level::Account,
    kind: Kind::Protocol,
    cost: Cost::Cheap,
    // Stricter than the cited invariant, which allows an Isolated balance below zero while the position is
    // liquidatable: here an account that owes more than it holds is flagged before it is liquidated too.
    cites: "tests/invariant/MarginInvariants.t.sol invariant_isolated_margin_balance_non_negative",
    check: equity_not_negative,
}];

/// The account does not owe more than it holds: neither its Cross balance nor an Isolated position's own balance
/// is below zero. Settled collateral alone is not the test: it is below zero for a healthy account whose open
/// positions' unsettled value covers it.
fn equity_not_negative(state: &State, owner: Owner) -> Verdict {
    let Owner::Account(user) = owner else {
        return Verdict::Unknown;
    };
    let view = account_view(state, user);
    let Some(balances) = view.balances else {
        return Verdict::Unknown;
    };
    if balances.cross_balance.is_negative() {
        return Verdict::Broken(format!("cross balance {}", balances.cross_balance));
    }
    for leg in &view.markets {
        if let Some(own) = leg.isolated
            && own.balance.is_negative()
        {
            let detail = format!("isolated balance {} in market {}", own.balance, leg.market);
            return Verdict::Broken(detail);
        }
    }
    Verdict::Holds
}
