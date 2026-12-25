//! Which accounts an event names.
//!
//! An event is listed under every account it names: an address field, a user id field, or the owner inside an
//! order id. What counts as an account is the exchange's own: a trader, a maker or taker, a liquidator, a payer
//! or receiver of collateral, an account whose margin or leverage changes. Contracts, tokens, protocols, fee
//! recipients, signers and access-manager members are not accounts, so they are not named; an address that
//! can never be resolved to a user id would sit among the pending entries for good.
//!
//! [`named`] is one exhaustive `match` with no wildcard arm: an event added to the ABI does not compile here
//! until someone decides what it names.

use std::collections::HashMap;

use alloy::primitives::Address;
use rise_log::LoggedLog;
use risex_abi::{Event, RisexEventsEvents as R, decode_raw};
use risex_state::ids::{RestingOrderId, WideOrderId};

/// An account as an event names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Named {
    /// By address; its user id is whatever the registry says (possibly not known yet).
    Address(Address),
    /// By the contracts' user id, directly or as the owner inside an order id.
    User(u32),
}

/// Appends to `out` every account `event` names, in field order, with repeats. The caller owns the list so
/// that one allocation serves a whole segment.
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
pub fn named(event: &Event, out: &mut Vec<Named>) {
    let e = match event {
        Event::Risex(e) => e,
        // A Stork feed update names a feed, not an account, and a token transfer names no account of ours.
        Event::Stork(_) | Event::Transfer(_) => return,
    };
    match e {
        R::ADL(e) => {
            out.push(Named::Address(e.account));
            out.extend(e.counterparties.iter().copied().map(Named::Address));
        }
        R::AccountRegistered(e) => {
            out.push(Named::Address(e.account));
            out.push(Named::User(e.userId));
        }
        R::AllowanceConsumed(e) => {
            out.push(Named::Address(e.account));
        }
        R::AllowanceLocked(e) => {
            out.push(Named::Address(e.account));
        }
        R::Approval(e) => {
            out.push(Named::Address(e.account));
        }
        R::AsyncVaultWithdrawalQueued(e) => {
            out.push(Named::Address(e.fromAccount));
        }
        R::BalanceUpdated(e) => {
            out.push(Named::Address(e.account));
        }
        R::BlacklistedAccount(e) => {
            out.push(Named::Address(e.account));
        }
        R::BuilderMaxFeeApproved(e) => {
            out.push(Named::User(e.userId));
        }
        R::CancelOrder(e) => {
            out.push(Named::User(WideOrderId(e.orderId.to()).owner()));
        }
        R::ClaimableRecorded(e) => {
            out.push(Named::Address(e.user));
        }
        R::CollateralTransferred(e) => {
            out.push(Named::Address(e.fromAccount));
            out.push(Named::Address(e.toAccount));
        }
        // The settlement of a delisted market's position (contracts v0.1.31).
        R::DelistedPositionSettled(e) => {
            out.push(Named::User(e.userId));
        }
        R::Deposited_0(e) => {
            out.push(Named::Address(e.payer));
            out.push(Named::Address(e.account));
        }
        R::Deposited_1(e) => {
            out.push(Named::Address(e.user));
        }
        R::DepositedCollateral(e) => {
            out.push(Named::Address(e.payer));
            out.push(Named::Address(e.receiver));
        }
        R::ForceCancelOrders(e) => {
            out.push(Named::Address(e.account));
            out.push(Named::Address(e.liquidator));
        }
        R::Liquidate(e) => {
            out.push(Named::Address(e.account));
            out.push(Named::Address(e.liquidator));
            out.push(Named::User(WideOrderId(e.orderId.to()).owner()));
        }
        R::MatchOtcOrder(e) => {
            out.push(Named::Address(e.maker));
            out.push(Named::Address(e.taker));
        }
        R::OnSettleMakerChunk_0(e) => {
            out.push(Named::User(RestingOrderId(e.makerOrderId.to()).owner()));
        }
        R::OnSettleMakerChunk_1(e) => {
            out.push(Named::User(RestingOrderId(e.makerOrderId.to()).owner()));
        }
        R::OnTakeLevel_0(e) => {
            out.push(Named::User(WideOrderId(e.takerOrderId.to()).owner()));
        }
        R::OnTakeLevel_1(e) => {
            out.push(Named::User(WideOrderId(e.takerOrderId.to()).owner()));
        }
        R::OrderBatchItemFailed(e) => {
            out.push(Named::Address(e.account));
        }
        R::OrderWithBuilder(e) => {
            out.push(Named::User(WideOrderId(e.orderId.to()).owner()));
            out.push(Named::Address(e.account));
        }
        R::OrderWithClientId(e) => {
            out.push(Named::User(WideOrderId(e.orderId.to()).owner()));
            out.push(Named::Address(e.account));
        }
        R::ParticipantAdded(e) => {
            out.push(Named::Address(e.account));
        }
        R::ParticipantFunded(e) => {
            out.push(Named::Address(e.account));
        }
        R::ParticipantRemoved(e) => {
            out.push(Named::Address(e.account));
        }
        R::PayoutCredited(e) => {
            out.push(Named::Address(e.account));
        }
        R::PlaceOrder(e) => {
            out.push(Named::User(WideOrderId(e.orderId.to()).owner()));
        }
        R::Recovered(e) => {
            out.push(Named::Address(e.user));
        }
        R::ReduceOnlyOrderAdjusted(e) => {
            out.push(Named::User(RestingOrderId(e.orderId.to()).owner()));
        }
        R::RegisterSigner(e) => {
            out.push(Named::Address(e.account));
        }
        R::RestingGapsBackfilled(e) => {
            out.push(Named::Address(e.account));
        }
        R::RevokeSigner(e) => {
            out.push(Named::Address(e.account));
        }
        R::RiskResolution(e) => {
            out.push(Named::Address(e.account));
        }
        R::SelectorBlacklistUpdated(e) => {
            out.push(Named::Address(e.account));
        }
        // The trusted makers of contracts v0.1.32: the account whose margin changes.
        R::SetMakerMarginScale(e) => {
            out.push(Named::User(e.userId));
        }
        R::SetTrustedMaker(e) => {
            out.push(Named::User(e.userId));
        }
        R::Takeover(e) => {
            out.push(Named::Address(e.account));
            out.push(Named::Address(e.rlp));
        }
        R::TopupRecovered(e) => {
            out.push(Named::Address(e.account));
        }
        R::UpdateFeeTier(e) => {
            out.push(Named::Address(e.account));
        }
        R::UpdateIsolatedPositionMarginBalance(e) => {
            out.push(Named::Address(e.account));
        }
        R::UpdateLeverage(e) => {
            out.push(Named::Address(e.account));
        }
        R::UpdateMarginMode(e) => {
            out.push(Named::Address(e.account));
        }
        R::UsdcDepositedToCollateral(e) => {
            out.push(Named::Address(e.account));
        }
        R::UserPaid(e) => {
            out.push(Named::User(e.userId));
        }
        R::VenueTransferred(e) => {
            out.push(Named::Address(e.fromAccount));
            out.push(Named::Address(e.toAccount));
        }
        R::WhitelistedAccount(e) => {
            out.push(Named::Address(e.account));
        }
        R::Withdrawn(e) => {
            out.push(Named::Address(e.account));
        }
        R::AsyncVaultQueueUpdated(_)
        | R::AuthorityUpdated(_)
        | R::BlacklistEnabled(_)
        | R::BridgeBlocklistSet(_)
        | R::BuilderActivated(_)
        | R::BuilderDeactivated(_)
        | R::BuilderFeeRecipientUpdated(_)
        | R::BuilderFeeVaultUpdated(_)
        | R::BuilderRegistered(_)
        | R::BungeeReceiverSet(_)
        | R::CampaignEnabledSet(_)
        | R::ClaimedBuilderFees(_)
        | R::ClaimedTradingFees(_)
        | R::CollateralManagerUpdated(_)
        | R::CollectedBuilderFees(_)
        | R::CollectedFees(_)
        | R::CollectedLiquidationFees(_)
        | R::ConfigUpdated(_)
        | R::DeductedFees(_)
        | R::EIP712DomainChanged(_)
        | R::EmergencyCleared(_)
        | R::EmergencyTriggered(_)
        | R::FallbackPriceUpdated(_)
        | R::FeeEnvelopeSet(_)
        | R::FeeManagerUpdated(_)
        | R::FeeRecipientUpdated(_)
        | R::FeedConfigured(_)
        | R::FeedEmaConfigured_0(_)
        | R::FeedEmaConfigured_1(_)
        | R::FeedFallbackOnlyUpdated(_)
        | R::FeedHaltUpdated(_)
        | R::FeedHoldUpdated(_)
        | R::FeedRegistered(_)
        | R::HookProtocolIdAssigned(_)
        | R::HooksRegistered(_)
        | R::ImpactCheckConfigured(_)
        | R::ImpactPricePushFailed(_)
        | R::Initialized(_)
        | R::LimitsSynced(_)
        | R::MaxBuilderFeeBpsCapUpdated(_)
        | R::MigrateStorkFeeds(_)
        | R::OpenMarket_0(_)
        | R::OpenMarket_1(_)
        | R::OperationCanceled(_)
        | R::OperationExecuted(_)
        | R::OperationScheduled(_)
        | R::OracleData(_)
        | R::OwnershipTransferred(_)
        | R::Paused(_)
        | R::PausedFunction(_)
        | R::PerpsFeedsConfigured(_)
        | R::PerpsImpactPricesUpdated(_)
        | R::PerpsPremiumEmaUpdated(_)
        | R::PolicyUpdated(_)
        | R::ProtocolFeeVaultUpdated(_)
        | R::RecipientUpdated(_)
        | R::RoleAdminChanged(_)
        | R::RoleGrantDelayChanged(_)
        | R::RoleGranted(_)
        | R::RoleGuardianChanged(_)
        | R::RoleLabel(_)
        | R::RoleRevoked(_)
        | R::RootCancelled(_)
        | R::RootPosted(_)
        | R::SeededCapitalRecipientSet(_)
        | R::SetDividendYield(_)
        | R::SetFundingClamp(_)
        | R::SetFundingDampener(_)
        | R::SetImpactNotionalBaseUsdc(_)
        | R::SetInterestRate(_)
        | R::SetMarkOracleConfig(_)
        | R::SetMarketLock(_)
        | R::SetMaxPriceAge(_)
        | R::SetOpenInterestLimit(_)
        | R::SetOracle(_)
        | R::SetPrice_0(_)
        | R::SetPrice_1(_)
        | R::SetStork(_)
        | R::SetTokenOracle(_)
        | R::SettleFundingRate(_)
        | R::SettlementProgressed(_)
        | R::SnapshotPremiumIndex(_)
        | R::SourceConfigUpdated(_)
        | R::SpotFeedConfigured(_)
        | R::SupportedCollateralToken(_)
        | R::SupportedTokenUpdated(_)
        | R::TargetAdminDelayUpdated(_)
        | R::TargetClosed(_)
        | R::TargetFunctionRoleUpdated(_)
        | R::TradingHaltUpdated(_)
        | R::TransferFeeUpdated(_)
        | R::TransferTradingFees(_)
        | R::UnrecordedRecovered(_)
        | R::Unpaused(_)
        | R::UnpausedFunction(_)
        | R::UnusedBudgetReturned(_)
        | R::UpdateDefaultMakerFee(_)
        | R::UpdateDefaultTakerFee(_)
        | R::UpdateGrowthDiscount(_)
        | R::UpdateLiquidationFeeReceiver(_)
        | R::UpdateMarketConfig_0(_)
        | R::UpdateMarketConfig_1(_)
        | R::UpdateMarketFeeTier(_)
        | R::UpdateRelayerFeeTier(_)
        | R::Upgraded(_)
        | R::WhitelistEnabled(_)
        | R::WindowConfigured(_)
        | R::WindowReset(_)
        | R::WithdrawTradingFees(_)
        | R::WithdrawnCollateral(_) => {}
    }
}

/// `Some((address, user))` when the event is the one that gives an address its user id.
pub const fn registers(event: &Event) -> Option<(Address, u32)> {
    match event {
        Event::Risex(R::AccountRegistered(e)) => Some((e.account, e.userId)),
        _ => None,
    }
}

/// An address and the user id its registration gives it.
type Registration = (Address, u32);

/// The accounts a log names and the registration it carries; `None` when the log does not decode.
pub fn decode_log(log: &LoggedLog) -> Option<(Vec<Named>, Option<Registration>)> {
    let event = decode_raw(&log.topics, &log.data).ok()?;
    let mut names = Vec::new();
    named(&event, &mut names);
    Some((names, registers(&event)))
}

/// What the logs of one transaction name once the addresses are resolved.
#[derive(Debug, Default)]
pub struct TxAccounts {
    /// For each user, how many of the logs name it, at most 255 (what `acct` stores).
    pub counts: HashMap<u32, u8>,
    /// For each log that names an address nobody has resolved: the users the log names, and those addresses,
    /// each list ascending and without repeats.
    pub unresolved: Vec<(Vec<u32>, Vec<Address>)>,
}

/// The naming rule of a transaction, for the builder and for the open segment alike: `logs` holds what each log
/// names ([`named`]) and `resolve` says which user an address is, if it is known. A log that names one account
/// twice, by address and inside an order id, counts once.
pub fn tx_accounts<E>(
    logs: &[Vec<Named>],
    mut resolve: impl FnMut(Address) -> Result<Option<u32>, E>,
) -> Result<TxAccounts, E> {
    let mut out = TxAccounts::default();
    for names in logs {
        let (mut users, mut addresses) = (Vec::new(), Vec::new());
        for name in names {
            match *name {
                Named::User(user) => users.push(user),
                Named::Address(a) => match resolve(a)? {
                    Some(user) => users.push(user),
                    None => addresses.push(a),
                },
            }
        }
        users.sort_unstable();
        users.dedup();
        addresses.sort_unstable();
        addresses.dedup();
        for &user in &users {
            let count = out.counts.entry(user).or_default();
            *count = count.saturating_add(1);
        }
        if !addresses.is_empty() {
            out.unresolved.push((users, addresses));
        }
    }
    Ok(out)
}
