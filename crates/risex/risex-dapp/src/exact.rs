//! Sets the fields the reducer marked inexact from the storage words the contracts stored.
//!
//! The reducer marks, and does not guess, what events do not determine: a position through zero in a market
//! without a book ([`Inexact::TakerFlip`]), an Isolated maker's credit with unknown gaps
//! ([`Inexact::IsolatedMakerCredit`]), a resting gap it could not compute ([`Inexact::RestingGap`]). The
//! contracts' storage determines all of them. A shred carries the words of every slot it wrote, as they are
//! after the whole shred, and the sealed side can read the same slots at the sealed block.
//!
//! The rules:
//!
//! - A word is the value after the transaction or shred it came with, so a patch is made once its marks are
//!   all raised, after the last transaction. Until then the account stays marked.
//! - A slot that is not listed was not written: the state's value stands. That is how a field that never
//!   changed is told from one the reducer could not compute, except where the state's value is itself
//!   unknown (the gaps of a [`Inexact::RestingGap`]) or the mark says the field did change (a position
//!   after a [`Inexact::TakerFlip`]): there a missing word leaves the mark, and is counted.
//! - Nothing is guessed: a field is set from a word or left marked.
//! - A patch sets state through the state's own setters, so what was touched is reported and the monitor
//!   publishes the account again.

use std::{collections::HashMap, path::Path, sync::Arc};

use alloy::primitives::{Address, I256, U256};
use rise_source::shred::words_of;
use risex_layout::{
    decode::{decode_balance, decode_gaps, decode_position},
    fields::Slots,
    layout::Layout,
    locate::extract,
    roots::Roots,
};
use risex_state::{
    gaps::Gaps,
    reduce::Inexact,
    state::{Contracts, State},
};
use tracing::{debug, warn};

use crate::risex::Risex;

/// The storage words of a shred or of a block, by contract and slot.
pub type Words = HashMap<(Address, U256), U256>;

/// The words a shred lists for the perps manager and the collateral manager, decoded from the text of its
/// `stateChanges` in one scan. Only these two contracts hold fields a patch sets.
pub fn shred_words(text: &str, contracts: &Contracts) -> Result<Words, serde_json::Error> {
    let (perps, collateral) = (contracts.perps_manager, contracts.collateral_manager);
    let [perps_words, collateral_words] = words_of(text, [perps, collateral])?;
    let mut words = HashMap::new();
    for (contract, listed) in [(perps, perps_words), (collateral, collateral_words)] {
        words.extend(
            listed
                .into_iter()
                .map(|(slot, word)| ((contract, slot), word)),
        );
    }
    Ok(words)
}

/// What an [`Exact`] reads and never changes: the layout files and the contracts.
#[derive(Debug)]
struct Fixed {
    roots: Roots,
    layout: Layout,
    contracts: Contracts,
}

/// The layout files, and how many marks were settled and how many were left. A clone shares the layout files
/// and keeps its own counts: a rollback copies the settling along with the state, and must not copy the files.
#[derive(Debug, Clone)]
pub struct Exact {
    fixed: Arc<Fixed>,
    /// Marks settled from storage words.
    pub patched: u64,
    /// Marks left: a slot could not be placed, or the words did not hold what the mark needs.
    pub unpatched: u64,
    /// Of the settled, the gaps restored from what the state held before the mark because the shred did not
    /// list their word (the others were set from a word).
    pub from_prior: u64,
}

impl Exact {
    /// Reads the roots and the layout the audit tools use (`audit/roots.toml`, `audit/layout/layout.json`).
    pub fn load(roots: &Path, layout: &Path, contracts: Contracts) -> eyre::Result<Self> {
        Ok(Self {
            fixed: Arc::new(Fixed {
                roots: Roots::load(roots)?,
                layout: Layout::load(layout)?,
                contracts,
            }),
            patched: 0,
            unpatched: 0,
            from_prior: 0,
        })
    }

    fn slots(&self) -> Slots<'_> {
        Slots {
            roots: &self.fixed.roots,
            layout: &self.fixed.layout,
            perps_manager: self.fixed.contracts.perps_manager,
            collateral_manager: self.fixed.contracts.collateral_manager,
        }
    }

    /// The slots to read for `marks`: what [`Self::patch`] looks up, for a caller that has to fetch the words
    /// (the sealed side). A field the layout cannot place is left out.
    pub fn wanted(&self, state: &State, marks: &[(u16, u32, Inexact)]) -> Vec<(Address, U256)> {
        let (slots, pm, cm) = (
            self.slots(),
            self.fixed.contracts.perps_manager,
            self.fixed.contracts.collateral_manager,
        );
        let mut out = Vec::new();
        for &(market, user, why) in marks {
            match why {
                Inexact::RestingGap => {
                    out.extend(slots.gaps(market, user).map(|slot| (pm, slot)));
                }
                Inexact::IsolatedMakerCredit | Inexact::TakerFlip => {
                    out.extend(
                        slots
                            .position(market, user)
                            .into_iter()
                            .flatten()
                            .map(|s| (pm, s)),
                    );
                    if why == Inexact::TakerFlip {
                        out.extend(slots.open_interest(market).map(|at| (pm, at.slot)));
                        for token in state.balance_tokens() {
                            out.extend(slots.balance(token, user).map(|at| (cm, at.slot)));
                        }
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Settles `reducer`'s open marks with the words of the shred a transaction ended, as the text of its
    /// `stateChanges`. The words are those after the whole shred, so the marks of all its transactions are
    /// settled together, after the last one and before the monitor reads what was touched.
    pub(crate) fn at_shred_end(&mut self, reducer: &mut Risex, storage: &str) {
        // A text that does not decode settles nothing: the marks stay and are counted.
        match shred_words(storage, &self.fixed.contracts) {
            Ok(words) => self.patch(reducer, &words),
            Err(error) => {
                // `null` is what the stream gives a shred whose frame had no `stateChanges`, and it counts
                // those (`StreamStats::missing_state_changes`): that is not worth a line a shred. A text that
                // is there and does not decode is.
                if storage.trim() == "null" {
                    debug!("a shred has no storage words");
                } else {
                    warn!(%error, "the storage words of a shred do not decode");
                }
                self.give_up(reducer);
            }
        }
    }

    /// Gives up on the reducer's open marks: they stay marked in the state, are counted in `unpatched`, and the
    /// list is emptied. For a caller that could not get the words to settle them with. Their gaps go too: the
    /// chain's word may have moved in the words lost, so they are no prior for a later mark of the account.
    pub fn give_up(&mut self, reducer: &mut Risex) {
        self.unpatched += reducer.open.len() as u64;
        reducer.open.clear();
        reducer.open_gaps.clear();
    }

    /// Settles the reducer's open marks from `words`, and empties the list. A mark that could not be settled
    /// stays marked in the state and is counted in `unpatched`.
    pub fn patch(&mut self, reducer: &mut Risex, words: &Words) {
        for (market, user, why) in std::mem::take(&mut reducer.open) {
            let prior = reducer
                .open_gaps
                .iter()
                .find(|(m, u, _)| (*m, *u) == (market, user))
                .map(|&(_, _, gaps)| gaps);
            match self.settle(&mut reducer.state, words, (market, user, why), prior) {
                Some(fields) => {
                    self.patched += 1;
                    debug!(market, user, ?why, fields, "a mark settled from storage");
                }
                None => {
                    // Counted in `unpatched`: a market without a book raises one per resting placement.
                    self.unpatched += 1;
                    debug!(
                        market,
                        user,
                        ?why,
                        "a mark could not be settled from storage"
                    );
                }
            }
        }
        // They belonged to the marks just settled: a later mark of the account starts from what this left.
        reducer.open_gaps.clear();
    }

    /// The fields set, `None` when the mark is left.
    fn settle(
        &mut self,
        state: &mut State,
        words: &Words,
        (market, user, why): (u16, u32, Inexact),
        prior: Option<Gaps>,
    ) -> Option<u8> {
        let slots = self.slots();
        let (pm, cm) = (
            self.fixed.contracts.perps_manager,
            self.fixed.contracts.collateral_manager,
        );
        if why == Inexact::RestingGap {
            // A word not listed was not written: the gaps are what the state held before it forgot them.
            let gaps = match words.get(&(pm, slots.gaps(market, user)?)).copied() {
                Some(word) => decode_gaps(word),
                None => {
                    let held = prior?;
                    self.from_prior += 1;
                    held
                }
            };
            state.seed_gaps(market, user, gaps);
            return Some(1);
        }
        // The position, from the slots listed: the others keep the state's value.
        let [first, second] = slots.position(market, user)?;
        let (w0, w1) = (
            words.get(&(pm, first)).copied(),
            words.get(&(pm, second)).copied(),
        );
        // A flip changed the size, so a shred that wrote the position lists its first word.
        if why == Inexact::TakerFlip && w0.is_none() {
            return None;
        }
        // The isolated balance is in the second word. An account whose balance missed an earlier credit and is
        // marked again looks the same without it, so the mark stays.
        if why == Inexact::IsolatedMakerCredit && w1.is_none() {
            return None;
        }
        let mut position = state.position(market, user);
        let mut fields = 0;
        if let Some(word) = w0 {
            let stored = decode_position(word, U256::ZERO);
            (position.size, position.quote) = (stored.size, stored.quote);
            fields += 2;
        }
        if let Some(word) = w1 {
            let stored = decode_position(U256::ZERO, word);
            position.last_funding = stored.last_funding;
            position.leverage = stored.leverage;
            position.margin_mode = stored.margin_mode;
            position.isolated_balance = stored.isolated_balance;
            fields += 4;
        }
        state.set_position(market, user, position);
        if why == Inexact::TakerFlip {
            let tokens: Vec<Address> = state.balance_tokens().collect();
            for token in tokens {
                let Some(at) = slots.balance(token, user) else {
                    continue;
                };
                if let Some(word) = words.get(&(cm, at.slot)).copied() {
                    let value: I256 = decode_balance(extract(word, &at));
                    state.set_balance(token, user, value);
                    fields += 1;
                }
            }
            if let Some(at) = slots.open_interest(market)
                && let Some(word) = words.get(&(pm, at.slot)).copied()
                && let Some(stored) = state.market(market)
            {
                let mut stored = stored.clone();
                stored.open_interest = extract(word, &at).to();
                state.set_market(market, stored);
                fields += 1;
            }
        }
        Some(fields)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use alloy::primitives::{Address, I256, U256};
    use risex_layout::locate::Location;
    use risex_state::{
        gaps::Gaps,
        position::{MarginMode, Position},
        reduce::Inexact,
        state::{Contracts, Funding, Market, State},
    };

    use super::Exact;
    use crate::risex::Risex;

    const USER: u32 = 9;
    const MARKET: u16 = 2;
    const TOKEN: Address = Address::repeat_byte(0x70);

    fn contracts() -> Contracts {
        let c = Address::repeat_byte;
        Contracts {
            perps_manager: c(1),
            orders_manager: c(2),
            collateral_manager: c(3),
            collateral_limit_keeper: c(9),
            fee_manager: c(4),
            funding: c(5),
            account_registry: c(6),
            oracle: c(7),
            stork: c(8),
            spot_manager: Address::repeat_byte(0x5a),
            token_manager: Address::repeat_byte(0x5b),
        }
    }

    fn exact() -> Exact {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../audit");
        Exact::load(
            std::path::Path::new(&format!("{dir}/roots.toml")),
            std::path::Path::new(&format!("{dir}/layout/layout.json")),
            contracts(),
        )
        .unwrap()
    }

    /// A reducer whose state holds a long of 4 in market 2 and a collateral balance of 100, with `marks` open.
    fn reducer(marks: &[Inexact]) -> Risex {
        let mut state = State::new(contracts());
        state.register(Address::repeat_byte(0xaa), USER);
        state.set_market(
            MARKET,
            Market {
                step_size: 1,
                step_price: 1,
                max_leverage: 20,
                maintenance_margin_factor: U256::from(40),
                quote_token: TOKEN,
                open_interest: 10,
                funding: Funding::default(),
            },
        );
        state.set_position(
            MARKET,
            USER,
            Position {
                size: 4,
                quote: -400,
                last_funding: 0,
                leverage: 5,
                margin_mode: MarginMode::Cross,
                isolated_balance: 0,
            },
        );
        state.set_balance(TOKEN, USER, I256::unchecked_from(100));
        let mut reducer = Risex::new(state);
        reducer.open = marks.iter().map(|why| (MARKET, USER, *why)).collect();
        reducer
    }

    /// The word a field's member sits in, `value` placed at the member's offset.
    fn placed(at: &Location, value: U256) -> U256 {
        value << (8 * usize::from(at.byte_offset))
    }

    #[test]
    fn a_resting_gap_is_set_from_the_gaps_word() {
        let mut exact = exact();
        let mut r = reducer(&[Inexact::RestingGap]);
        let slot = exact.slots().gaps(MARKET, USER).unwrap();
        let word = U256::from(5) | (U256::from(7) << 128);
        let words = std::collections::HashMap::from([((contracts().perps_manager, slot), word)]);
        exact.patch(&mut r, &words);
        assert_eq!(exact.patched, 1);
        assert_eq!(r.state.gaps(MARKET, USER), Some(Gaps { bid: 5, ask: 7 }));
        assert_eq!((exact.patched, exact.unpatched), (1, 0));
        assert!(r.open.is_empty());
    }

    /// A word that is not listed was not written: the gaps the state held before the mark stand.
    #[test]
    fn an_unlisted_gaps_word_leaves_the_gaps_held_before_the_mark() {
        let mut exact = exact();
        let mut r = reducer(&[Inexact::RestingGap]);
        r.open_gaps.push((MARKET, USER, Gaps { bid: 3, ask: 4 }));
        let words = std::collections::HashMap::new();
        exact.patch(&mut r, &words);
        assert_eq!(exact.patched, 1);
        assert_eq!(r.state.gaps(MARKET, USER), Some(Gaps { bid: 3, ask: 4 }));
        assert_eq!((exact.patched, exact.unpatched), (1, 0));
        assert_eq!(
            exact.from_prior, 1,
            "settled from what was held, not from a word"
        );
    }

    /// The gaps held before a mark belong to the settling that used them: a later mark of the account falls
    /// back on what the earlier settling left, not on what was held before that.
    #[test]
    fn a_settling_does_not_leave_its_old_gaps_for_the_next_mark() {
        let mut exact = exact();
        let mut r = reducer(&[Inexact::RestingGap]);
        r.open_gaps.push((MARKET, USER, Gaps { bid: 1, ask: 1 }));
        let slot = exact.slots().gaps(MARKET, USER).unwrap();
        let word = U256::from(5) | (U256::from(7) << 128);
        let words = std::collections::HashMap::from([((contracts().perps_manager, slot), word)]);
        exact.patch(&mut r, &words);
        assert!(r.open_gaps.is_empty());
        assert_eq!(exact.from_prior, 0, "the first settling used the word");
        // The account is marked again in the same block, and this shred does not list the word.
        r.open = vec![(MARKET, USER, Inexact::RestingGap)];
        r.open_gaps.push((MARKET, USER, Gaps { bid: 5, ask: 7 }));
        exact.patch(&mut r, &std::collections::HashMap::new());
        assert_eq!(r.state.gaps(MARKET, USER), Some(Gaps { bid: 5, ask: 7 }));
    }

    /// Marks given up on are not settled, so the gaps held before them are no prior for a later mark: the chain's
    /// word may have moved in the shred whose words were lost. The later mark of the account is left and counted.
    #[test]
    fn a_giving_up_does_not_leave_its_gaps_for_the_next_mark() {
        let mut exact = exact();
        let mut r = reducer(&[Inexact::RestingGap]);
        r.open_gaps.push((MARKET, USER, Gaps { bid: 3, ask: 4 }));
        exact.give_up(&mut r);
        assert!(r.open.is_empty());
        assert_eq!(exact.unpatched, 1);
        // The account is marked again in the same block, and this shred does not list the gaps word.
        r.open = vec![(MARKET, USER, Inexact::RestingGap)];
        exact.patch(&mut r, &std::collections::HashMap::new());
        assert_eq!(r.state.gaps(MARKET, USER), None);
        assert_eq!(
            (exact.patched, exact.unpatched, exact.from_prior),
            (0, 2, 0)
        );
    }

    /// A shred with no text (the stream gives it `null`) and one whose text does not decode both give up.
    #[test]
    fn a_missing_text_and_an_undecodable_one_both_give_up_the_marks() {
        for text in ["null", "[]"] {
            let mut exact = exact();
            let mut r = reducer(&[Inexact::RestingGap]);
            r.open_gaps.push((MARKET, USER, Gaps { bid: 3, ask: 4 }));
            exact.at_shred_end(&mut r, text);
            assert!(r.open.is_empty() && r.open_gaps.is_empty(), "{text}");
            assert_eq!(
                (exact.patched, exact.unpatched, exact.from_prior),
                (0, 1, 0),
                "{text}"
            );
        }
    }

    #[test]
    fn a_resting_gap_without_its_word_stays_marked() {
        let mut exact = exact();
        let mut r = reducer(&[Inexact::RestingGap]);
        let words = std::collections::HashMap::new();
        exact.patch(&mut r, &words);
        assert_eq!(exact.patched, 0);
        assert_eq!(r.state.gaps(MARKET, USER), None);
        assert_eq!((exact.patched, exact.unpatched), (0, 1));
    }

    /// A flip: the position, every token's balance and the open interest are set from their words.
    #[test]
    fn a_taker_flip_is_set_from_the_position_balances_and_open_interest() {
        let mut exact = exact();
        let (pm, cm) = (contracts().perps_manager, contracts().collateral_manager);
        let mut r = reducer(&[Inexact::TakerFlip]);
        let other = Address::repeat_byte(0x71);
        r.state.set_balance(other, USER, I256::unchecked_from(50));
        let slots = exact.slots();
        let [first, second] = slots.position(MARKET, USER).unwrap();
        let (b1, b2) = (
            slots.balance(TOKEN, USER).unwrap(),
            slots.balance(other, USER).unwrap(),
        );
        let oi = slots.open_interest(MARKET).unwrap();
        // Size -3, quote 300; funding snapshot 0, leverage 5, Isolated, isolated balance 11.
        let w0 = U256::from((-3_i128) as u128) | (U256::from(300) << 128);
        let w1 = (U256::from(5) << 128) | (U256::from(1) << 136) | (U256::from(11) << 144);
        let words = std::collections::HashMap::from([
            ((pm, first), w0),
            ((pm, second), w1),
            ((cm, b1.slot), U256::from(70)),
            ((cm, b2.slot), U256::from(80)),
            ((pm, oi.slot), placed(&oi, U256::from(13))),
        ]);
        exact.patch(&mut r, &words);
        assert_eq!(exact.patched, 1);
        let p = r.state.position(MARKET, USER);
        assert_eq!((p.size, p.quote), (-3, 300));
        assert_eq!(
            (p.margin_mode, p.isolated_balance),
            (MarginMode::Isolated, 11)
        );
        assert_eq!(r.state.balance(TOKEN, USER), I256::unchecked_from(70));
        assert_eq!(r.state.balance(other, USER), I256::unchecked_from(80));
        assert_eq!(r.state.market(MARKET).unwrap().open_interest, 13);
    }

    /// A flip whose position the shred does not list is a contradiction, not "unchanged".
    #[test]
    fn a_taker_flip_without_a_position_word_stays_marked_and_changes_nothing() {
        let mut exact = exact();
        let mut r = reducer(&[Inexact::TakerFlip]);
        let slot = exact.slots().balance(TOKEN, USER).unwrap().slot;
        let words = std::collections::HashMap::from([(
            (contracts().collateral_manager, slot),
            U256::from(1),
        )]);
        exact.patch(&mut r, &words);
        assert_eq!(exact.patched, 0);
        assert_eq!(r.state.position(MARKET, USER).size, 4);
        assert_eq!(r.state.balance(TOKEN, USER), I256::unchecked_from(100));
        assert_eq!((exact.patched, exact.unpatched), (0, 1));
    }

    /// An Isolated maker's credit: the position's isolated balance is set from the second word; a first
    /// word, if listed, sets the size and quote the fill wrote.
    #[test]
    fn an_isolated_maker_credit_is_set_from_the_position_words() {
        let mut exact = exact();
        let mut r = reducer(&[Inexact::IsolatedMakerCredit]);
        let [_, second] = exact.slots().position(MARKET, USER).unwrap();
        let w1 = (U256::from(5) << 128) | (U256::from(1) << 136) | (U256::from(21) << 144);
        let words = std::collections::HashMap::from([((contracts().perps_manager, second), w1)]);
        exact.patch(&mut r, &words);
        assert_eq!(exact.patched, 1);
        let p = r.state.position(MARKET, USER);
        assert_eq!(p.isolated_balance, 21);
        assert_eq!(p.size, 4, "the first word is not listed: the size stands");
        assert!(!r.state.isolated_unknown(MARKET, USER));
    }

    /// The isolated balance is in the second word. Without it the credit cannot be told from a balance that
    /// missed an earlier credit and was marked again, so the mark stays.
    #[test]
    fn an_isolated_maker_credit_without_the_second_word_stays_marked() {
        let mut exact = exact();
        let mut r = reducer(&[Inexact::IsolatedMakerCredit]);
        let [first, _] = exact.slots().position(MARKET, USER).unwrap();
        let words =
            std::collections::HashMap::from([((contracts().perps_manager, first), U256::from(1))]);
        exact.patch(&mut r, &words);
        assert_eq!(exact.patched, 0);
        exact.patch(
            &mut reducer(&[Inexact::IsolatedMakerCredit]),
            &std::collections::HashMap::new(),
        );
        assert_eq!(r.state.position(MARKET, USER).size, 4, "nothing was set");
        assert_eq!((exact.patched, exact.unpatched), (0, 2));
    }

    #[test]
    fn wanted_lists_the_slots_a_patch_reads_and_no_more() {
        let exact = exact();
        let r = reducer(&[]);
        let marks = [(MARKET, USER, Inexact::RestingGap)];
        assert_eq!(exact.wanted(&r.state, &marks).len(), 1);
        let marks = [(MARKET, USER, Inexact::TakerFlip)];
        // Two position words, one balance (one token), the open interest.
        assert_eq!(exact.wanted(&r.state, &marks).len(), 4);
    }
}
