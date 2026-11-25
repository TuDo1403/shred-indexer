//! The pending-thread half: the balance of one token of each user a transaction touched.

use alloy::primitives::{Address, U256};
use rise_plugin::{Dapp, Keys, Plugin, Route, TxView};
use risex_state::{state::State, touched::Touched};

use crate::consume::AirdropWorker;

/// What `extract` produces: a user's balance of the token, as the state holds it after a flush.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AirdropRecord {
    /// The user's id: the key the worker keeps its balance under.
    pub user: u32,
    /// The user's account, as the registry holds it; `None` while no account is registered for the id, and then the
    /// worker keeps the balance and waits for one.
    pub account: Option<Address>,
    /// The collateral balance of the token, in the unit the state keeps it in. A balance below zero is a debt, and
    /// counts as zero: an airdrop has no negative share.
    pub balance: U256,
}

/// The airdrop's plugin: it says the balance of `token` of every user a transaction touched, and the whole set at the
/// start. It runs in a replay only (`DESIGN.md`).
#[derive(Debug)]
pub struct Airdrop {
    token: Address,
    /// The users a transaction touched since the last extract, repeats included.
    noted: Vec<u32>,
}

impl Airdrop {
    /// `token=<address>`, the only option and a required one: the token whose balances are averaged.
    pub fn from_options(options: Option<&str>) -> Result<Self, String> {
        Ok(Self {
            token: token(options.ok_or("token is not given: airdrop needs token=<address>")?)?,
            noted: Vec::new(),
        })
    }

    /// The token whose balances are averaged.
    pub const fn token(&self) -> Address {
        self.token
    }
}

/// `token=<address>`: the value of the option, and the message that refuses anything else.
fn token(options: &str) -> Result<Address, String> {
    let mut found = None;
    for pair in options.split(',') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!("{pair:?} is not token=<address>"));
        };
        if key != "token" {
            return Err(format!("unknown option {key:?}: airdrop takes token"));
        }
        let address = value
            .parse::<Address>()
            .map_err(|_| format!("token={value:?} is not an address"))?;
        if found.replace(address).is_some() {
            return Err("token is given twice".to_owned());
        }
    }
    found.ok_or_else(|| "token is not given".to_owned())
}

/// The record of `user`.
fn record(s: &State, token: Address, user: u32) -> AirdropRecord {
    let balance = s.balance(token, user);
    AirdropRecord {
        user,
        account: s.account(user),
        balance: if balance.is_negative() {
            U256::ZERO
        } else {
            balance.into_raw()
        },
    }
}

impl<D: Dapp<State = State, Touched = Touched>> Plugin<D> for Airdrop {
    type Record = AirdropRecord;
    type Worker = AirdropWorker;
    const NAME: &'static str = "airdrop";
    // The worker counts a block when its time comes.
    const WANTS_TIME: bool = true;

    // Every write of a balance reports its user as touched, so these are the users whose balance may have moved. It
    // may be a balance of another token; the record then says what it was.
    fn note(&mut self, tx: &TxView<'_, D>) {
        self.noted.extend_from_slice(&tx.touched.users);
    }

    fn extract(&mut self, s: &State, out: &mut Vec<AirdropRecord>) {
        self.noted.sort_unstable();
        self.noted.dedup();
        let token = self.token;
        out.extend(self.noted.drain(..).map(|user| record(s, token, user)));
    }

    fn full(&mut self, s: &State, _keys: &Keys, out: &mut Vec<AirdropRecord>) {
        // The full set says everything: what was noted before it is not said again.
        self.noted.clear();
        let token = self.token;
        out.extend(
            s.balances()
                .filter(|((held, _), _)| *held == token)
                .map(|((_, user), _)| record(s, token, user)),
        );
    }

    // `Route::All` is for every worker, so the amounts are right only while one worker runs the plugin (its row in
    // `plugins.rs` gives it one): the tree is built once over all users, at the end. Several would each hold every
    // user and write the same two files.
    fn route(_: &AirdropRecord) -> Route {
        Route::All
    }

    fn worker(&self) -> AirdropWorker {
        AirdropWorker::default()
    }
}
