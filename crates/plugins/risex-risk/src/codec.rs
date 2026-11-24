//! What a record of the risk plugin is in the ring, byte for byte: the payload of a frame whose kind is a
//! record or a market row (`rise-feed`'s `frame.rs` has the frame around it).
//!
//! An `Option` is a tag byte (0 none, 1 some) and the value at its full width, zero when none. A `Result` of a
//! leg's input is one tag byte (0 ok, 1 to 5 the [`Unknown`] that stands for the error) and the input at its
//! full width, zero when it is an error: every leg has the same size, so a record is as long as its legs.
//! `decode` refuses a non-zero byte where the format says zero, so two different byte strings never decode
//! to the same record.
//!
//! | kind | payload |
//! |---|---|
//! | 1 record | user `u32`, address `[u8; 20]`, active `u8`, stored (option of `I256`, 33), leg count `u16`, legs |
//! | leg (230) | market `u16`, margin mode `u8`, input tag `u8`, then 226: position (size, quote, last funding as `i128`; leverage `u8`; margin mode `u8`; isolated balance `u128`), pnl `I256`, buy, sell, order notional `U256`, gaps (bid, ask as `u128`) |
//! | 2 market | market `u16`, mark (option of `U256`, 33), accumulated funding `i128`, maintenance factor `U256`, has book `u8` |

use crate::{Leg, MarketRow, RiskRecord};
use alloy::primitives::{Address, I256, U256};
use rise_plugin::{Codec, Malformed, TooLarge};
use risex_state::{
    gaps::Gaps,
    position::{MarginMode, Position},
};
use risex_views::{LegInput, Unknown};

use crate::extract::RiskItem;

/// The most legs a record may have in a frame. An account in more markets than this is not published: the
/// feed says it lost something instead.
pub const MAX_LEGS: usize = 256;

const RECORD_HEAD: usize = 60;
const LEG: usize = 230;
const LEG_INPUT: usize = LEG - 4;

const RECORD: u8 = 1;
const MARKET: u8 = 2;

/// Why a payload is not a record.
type Why = &'static str;

impl Codec for RiskItem {
    const MAX_BYTES: usize = RECORD_HEAD + LEG * MAX_LEGS;

    fn kind(&self) -> u8 {
        match self {
            Self::Record(_) => RECORD,
            Self::Market(_) => MARKET,
        }
    }

    fn encode(&self, out: &mut [u8]) -> Result<usize, TooLarge> {
        let mut put = Put { out, at: 0 };
        match self {
            Self::Record(record) => {
                if record.legs.len() > MAX_LEGS {
                    return Err(TooLarge {
                        bytes: RECORD_HEAD + LEG * record.legs.len(),
                        max: Self::MAX_BYTES,
                    });
                }
                put.record(record);
            }
            Self::Market(row) => put.market(row),
        }
        Ok(put.at)
    }

    fn decode(kind: u8, bytes: &[u8]) -> Result<Self, Malformed> {
        let mut get = Get(bytes);
        let item = match kind {
            RECORD => get.record().map(Self::Record),
            MARKET => get.market().map(Self::Market),
            _ => Err("not a kind of the risk plugin"),
        };
        // What is left is the padding to the next word.
        item.and_then(|item| {
            if get.0.len() >= 8 || get.0.iter().any(|&b| b != 0) {
                return Err("padding is not zero, or longer than a word");
            }
            Ok(item)
        })
        .map_err(|why| Malformed { kind, why })
    }
}

/// A cursor over the output.
struct Put<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl Put<'_> {
    fn bytes(&mut self, bytes: &[u8]) {
        self.out[self.at..self.at + bytes.len()].copy_from_slice(bytes);
        self.at += bytes.len();
    }

    fn zeros(&mut self, n: usize) {
        self.out[self.at..self.at + n].fill(0);
        self.at += n;
    }

    fn flag(&mut self, flag: bool) {
        self.bytes(&[u8::from(flag)]);
    }

    fn u256(&mut self, value: U256) {
        self.bytes(&value.to_le_bytes::<32>());
    }

    fn i256(&mut self, value: I256) {
        self.bytes(&value.to_le_bytes::<32>());
    }

    fn market(&mut self, row: &MarketRow) {
        self.bytes(&row.market.to_le_bytes());
        match row.mark {
            Some(mark) => {
                self.flag(true);
                self.u256(mark);
            }
            None => self.zeros(33),
        }
        self.bytes(&row.accumulated_funding.to_le_bytes());
        self.u256(row.maintenance_margin_factor);
        self.flag(row.has_book);
    }

    fn record(&mut self, record: &RiskRecord) {
        self.bytes(&record.user.to_le_bytes());
        self.bytes(record.address.as_slice());
        self.flag(record.active);
        match record.stored {
            Some(stored) => {
                self.flag(true);
                self.i256(stored);
            }
            None => self.zeros(33),
        }
        self.bytes(&(record.legs.len() as u16).to_le_bytes());
        for leg in &record.legs {
            self.leg(leg);
        }
    }

    fn leg(&mut self, leg: &Leg) {
        self.bytes(&leg.market.to_le_bytes());
        self.bytes(&[leg.margin_mode as u8]);
        match &leg.input {
            Ok(input) => {
                self.bytes(&[0]);
                self.input(input);
            }
            Err(unknown) => {
                self.bytes(&[unknown_tag(*unknown)]);
                self.zeros(LEG_INPUT);
            }
        }
    }

    fn input(&mut self, input: &LegInput) {
        let position = &input.position;
        self.bytes(&position.size.to_le_bytes());
        self.bytes(&position.quote.to_le_bytes());
        self.bytes(&position.last_funding.to_le_bytes());
        self.bytes(&[position.leverage, position.margin_mode as u8]);
        self.bytes(&position.isolated_balance.to_le_bytes());
        self.i256(input.pnl);
        self.u256(input.buy);
        self.u256(input.sell);
        self.u256(input.order_notional);
        self.bytes(&input.gaps.bid.to_le_bytes());
        self.bytes(&input.gaps.ask.to_le_bytes());
    }
}

const fn unknown_tag(unknown: Unknown) -> u8 {
    match unknown {
        Unknown::NoMark => 1,
        Unknown::NoBook => 2,
        Unknown::NoGaps => 3,
        Unknown::Projection => 4,
        Unknown::Credit => 5,
    }
}

/// A cursor over the input.
struct Get<'a>(&'a [u8]);

impl Get<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Why> {
        let (head, rest) = self.0.split_at_checked(n).ok_or("too short")?;
        self.0 = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Why> {
        self.take(N)?.try_into().map_err(|_| "too short")
    }

    fn byte(&mut self) -> Result<u8, Why> {
        Ok(self.array::<1>()?[0])
    }

    fn flag(&mut self) -> Result<bool, Why> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err("a flag is neither 0 nor 1"),
        }
    }

    fn zeros(&mut self, n: usize) -> Result<(), Why> {
        if self.take(n)?.iter().all(|&b| b == 0) {
            Ok(())
        } else {
            Err("bytes that are zero in the format are not")
        }
    }

    fn u256(&mut self) -> Result<U256, Why> {
        Ok(U256::from_le_bytes(self.array::<32>()?))
    }

    fn i256(&mut self) -> Result<I256, Why> {
        Ok(I256::from_le_bytes(self.array::<32>()?))
    }

    fn mode(&mut self) -> Result<MarginMode, Why> {
        match self.byte()? {
            0 => Ok(MarginMode::Cross),
            1 => Ok(MarginMode::Isolated),
            _ => Err("not a margin mode"),
        }
    }

    fn market(&mut self) -> Result<MarketRow, Why> {
        Ok(MarketRow {
            market: u16::from_le_bytes(self.array()?),
            mark: if self.flag()? {
                Some(self.u256()?)
            } else {
                self.zeros(32)?;
                None
            },
            accumulated_funding: i128::from_le_bytes(self.array()?),
            maintenance_margin_factor: self.u256()?,
            has_book: self.flag()?,
        })
    }

    fn record(&mut self) -> Result<RiskRecord, Why> {
        let user = u32::from_le_bytes(self.array()?);
        let address = Address::from(self.array::<20>()?);
        let active = self.flag()?;
        let stored = if self.flag()? {
            Some(self.i256()?)
        } else {
            self.zeros(32)?;
            None
        };
        let count = usize::from(u16::from_le_bytes(self.array()?));
        if count > MAX_LEGS {
            return Err("more legs than a record may have");
        }
        let mut legs = Vec::with_capacity(count);
        for _ in 0..count {
            legs.push(self.leg()?);
        }
        Ok(RiskRecord {
            user,
            address,
            active,
            stored,
            legs,
        })
    }

    fn leg(&mut self) -> Result<Leg, Why> {
        let market = u16::from_le_bytes(self.array()?);
        let margin_mode = self.mode()?;
        let input = match self.byte()? {
            0 => Ok(self.input()?),
            tag @ 1..=5 => {
                self.zeros(LEG_INPUT)?;
                Err(match tag {
                    1 => Unknown::NoMark,
                    2 => Unknown::NoBook,
                    3 => Unknown::NoGaps,
                    4 => Unknown::Projection,
                    _ => Unknown::Credit,
                })
            }
            _ => return Err("not an input tag"),
        };
        Ok(Leg {
            market,
            margin_mode,
            input,
        })
    }

    fn input(&mut self) -> Result<LegInput, Why> {
        let position = Position {
            size: i128::from_le_bytes(self.array()?),
            quote: i128::from_le_bytes(self.array()?),
            last_funding: i128::from_le_bytes(self.array()?),
            leverage: self.byte()?,
            margin_mode: self.mode()?,
            isolated_balance: u128::from_le_bytes(self.array()?),
        };
        Ok(LegInput {
            position,
            pnl: self.i256()?,
            buy: self.u256()?,
            sell: self.u256()?,
            order_notional: self.u256()?,
            gaps: Gaps {
                bid: u128::from_le_bytes(self.array()?),
                ask: u128::from_le_bytes(self.array()?),
            },
        })
    }
}
