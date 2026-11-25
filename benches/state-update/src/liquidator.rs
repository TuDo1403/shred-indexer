//! The liquidator's state from the population, and its detection as its health monitor runs it.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    hint::black_box,
    sync::Arc,
    task::{Context, Poll},
};

use alloy_json_rpc::{RequestPacket, Response, ResponsePacket, ResponsePayload, SerializedRequest};
use alloy_primitives::{
    Address, I256, U256,
    aliases::{U24, U40, U80, U112},
    hex,
};
use alloy_rpc_client::RpcClient;
use alloy_rpc_types_eth::{BlockId, Log as RpcLog};
use alloy_sol_types::SolCall;
use alloy_transport::{TransportError, TransportFut};
use imbl::OrdMap;
use risex_liquidator::{
    common::{
        abi::{
            OrdersManager::{
                Config, Order, getAllOpenOrdersCall, getBookConfigCall, getOrderCall,
                getOrderFlagsCall, getOrderSeqIdCall,
            },
            PerpsManager::{MarketConfig, Position, RestingGaps},
        },
        rpc::BlockReader,
        solidity::LibPerpsRiskResolution,
    },
    state::{
        account::{AccountWorld, Collateral},
        health,
        market::{Market, MarketWorld},
        order::OrderBook,
        price::{PriceEvent, PriceWorld, Trigger},
    },
    types::{
        config::RISExAddresses,
        primitives::{MarketId, UserId},
        risk::{Risk, Verdict},
    },
};
use serde_json::value::RawValue;

use crate::pop::Rec;

/// What the liquidator's two watch channels hold.
pub struct Liq {
    pub portfolio: Option<(MarketWorld, AccountWorld)>,
    pub prices: Option<PriceWorld>,
}

/// The order-book reads `OrderBook::from_block` makes, answered from the population's orders.
///
/// The liquidator's `OrderBook` has private fields and its market grid is only set by `from_block`, so the one
/// public way to fill it is to serve its RPC reads. This is that server, in process.
#[derive(Default)]
struct Chain {
    open: HashMap<(u16, u32), Vec<u64>>,
    /// `(order, seq id, flags)` by `(market, raw resting id)`.
    orders: HashMap<(u16, u64), (Order, u16, u8)>,
    configs: HashMap<u16, Config>,
}

impl Chain {
    fn answer(&self, request: &SerializedRequest) -> Box<RawValue> {
        let params: serde_json::Value =
            serde_json::from_str(request.params().expect("params").get()).expect("params json");
        let call = &params[0];
        let input = call["input"]
            .as_str()
            .or_else(|| call["data"].as_str())
            .expect("call input");
        let data = hex::decode(input).expect("hex input");
        let selector: [u8; 4] = data[..4].try_into().expect("selector");
        let out = match selector {
            getAllOpenOrdersCall::SELECTOR => {
                let c = getAllOpenOrdersCall::abi_decode(&data).expect("decode");
                let ids: Vec<U40> = self
                    .open
                    .get(&(c.marketId, c.userId))
                    .map(|ids| ids.iter().map(|&id| U40::from(id)).collect())
                    .unwrap_or_default();
                getAllOpenOrdersCall::abi_encode_returns(&ids)
            }
            getBookConfigCall::SELECTOR => {
                let c = getBookConfigCall::abi_decode(&data).expect("decode");
                let config = self.configs.get(&c.marketId).cloned().unwrap_or(Config {
                    stepSize: 0,
                    stepPrice: 0,
                });
                getBookConfigCall::abi_encode_returns(&config)
            }
            getOrderCall::SELECTOR => {
                let c = getOrderCall::abi_decode(&data).expect("decode");
                getOrderCall::abi_encode_returns(&self.orders[&(c.marketId, c.orderId.to())].0)
            }
            getOrderSeqIdCall::SELECTOR => {
                let c = getOrderSeqIdCall::abi_decode(&data).expect("decode");
                getOrderSeqIdCall::abi_encode_returns(&self.orders[&(c.marketId, c.orderId.to())].1)
            }
            getOrderFlagsCall::SELECTOR => {
                let c = getOrderFlagsCall::abi_decode(&data).expect("decode");
                getOrderFlagsCall::abi_encode_returns(&self.orders[&(c.marketId, c.orderId.to())].2)
            }
            other => panic!("unexpected call {other:?}"),
        };
        RawValue::from_string(format!("\"0x{}\"", hex::encode(out))).expect("raw json")
    }
}

#[derive(Clone)]
struct Mock(Arc<Chain>);

impl tower::Service<RequestPacket> for Mock {
    type Response = ResponsePacket;
    type Error = TransportError;
    type Future = TransportFut<'static>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, packet: RequestPacket) -> Self::Future {
        let chain = self.0.clone();
        Box::pin(async move {
            let answer = |request: &SerializedRequest| Response {
                id: request.id().clone(),
                payload: ResponsePayload::Success(chain.answer(request)),
            };
            Ok(match &packet {
                RequestPacket::Single(request) => ResponsePacket::Single(answer(request)),
                other => ResponsePacket::Batch(other.requests().iter().map(answer).collect()),
            })
        })
    }
}

fn int<T: std::str::FromStr>(s: &str) -> T
where
    T::Err: std::fmt::Debug,
{
    s.parse().expect("integer")
}

/// The liquidator's three worlds as it would hold them: every account with a leg read, nobody dirty.
fn load_world(recs: &[Rec], block: u64) -> Liq {
    let mut markets = OrdMap::new();
    let mut prices = BTreeMap::new();
    let mut owners = OrdMap::new();
    let mut positions = OrdMap::new();
    let mut collateral = OrdMap::new();
    let mut chain = Chain::default();
    let mut legs: Vec<(UserId, MarketId)> = Vec::new();
    for rec in recs {
        match rec {
            Rec::Meta { .. } | Rec::EmptyLeg { .. } => {}
            Rec::Market {
                id,
                mm_factor,
                max_leverage,
                step_size,
                step_price,
                funding,
                mark,
            } => {
                let config = MarketConfig {
                    name: format!("market-{id}"),
                    quote: Address::ZERO,
                    unlocked: true,
                    maxLeverage: *max_leverage,
                    maintenanceMarginFactor: int::<U256>(mm_factor).to::<U80>(),
                    minOrderStep: 0,
                    maxOrderStep: 0,
                    oiLimitSteps: 0,
                    stepSize: *step_size,
                    stepPrice: *step_price,
                    matchPriceBandBps: U24::ZERO,
                };
                markets.insert(
                    *id,
                    Market {
                        config,
                        accumulated_funding: Some(int::<I256>(funding)),
                    },
                );
                chain.configs.insert(
                    *id,
                    Config {
                        stepSize: *step_size,
                        stepPrice: *step_price,
                    },
                );
                if let Some(mark) = mark {
                    prices.insert(*id, int::<U256>(mark));
                }
            }
            Rec::Account {
                user,
                owner,
                stored,
                pnl,
                legs: n,
            } => {
                owners.insert(*user, owner.parse::<Address>().expect("address"));
                if *n > 0 {
                    let stored = int::<I256>(stored.as_deref().expect("a view"));
                    collateral.insert(*user, Some(Collateral::new(stored, int(pnl))));
                }
            }
            Rec::Leg {
                user,
                market,
                size,
                quote,
                last_funding,
                leverage,
                margin_mode,
                isolated_balance,
                gap_bid,
                gap_ask,
            } => {
                let position = Position {
                    size: int(size),
                    quoteAmount: int(quote),
                    lastFundingPayment: int(last_funding),
                    leverage: *leverage,
                    marginMode: *margin_mode,
                    isolatedUsdcBalance: U112::from(int::<u128>(isolated_balance)),
                };
                let gaps = RestingGaps {
                    bid: int(gap_bid),
                    ask: int(gap_ask),
                };
                positions.insert((*user, *market), Some((position, gaps)));
                legs.push((*user, *market));
            }
            Rec::Order {
                user,
                market,
                id,
                tick,
                open_steps,
                seq,
                reduce_only,
                fee_ppm,
                ..
            } => {
                chain.open.entry((*market, *user)).or_default().push(*id);
                let row = Order {
                    sizeSteps: *open_steps,
                    filledSteps: 0,
                    feeBps: *fee_ppm,
                    builderFeeBps: 0,
                    tick: U24::from(*tick),
                    epochId: 0,
                    builderId: 0,
                };
                chain
                    .orders
                    .insert((*market, *id), (row, *seq, u8::from(*reduce_only)));
            }
        }
    }

    let addresses = RISExAddresses {
        perps_manager: Address::ZERO,
        funding_rate: Address::ZERO,
        risex_oracle: Address::ZERO,
        account_registry: Address::ZERO,
        orders_manager: Address::ZERO,
        collateral_manager: Address::ZERO,
        collateral_limit_keeper: Address::ZERO,
        multicall3: Address::ZERO,
        risex_adapter: None,
        xlp_take_over_side_car: None,
        liquidation_whitelist: HashSet::new(),
    };
    let client = RpcClient::new(Mock(Arc::new(chain)), true);
    let reader = BlockReader::new(client, BlockId::latest(), &addresses);
    let total_markets = markets.keys().copied().max().unwrap_or(0);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let book = runtime
        .block_on(OrderBook::from_block(&reader, &legs, total_markets))
        .expect("order book");
    let accounts = AccountWorld {
        owners,
        positions,
        book,
        collateral,
        total_markets,
        head: block,
    };
    Liq {
        portfolio: Some((MarketWorld { markets }, accounts)),
        prices: Some(PriceWorld {
            mark_prices: prices,
            trigger: Trigger::new(block, 0),
        }),
    }
}

/// What the health monitor does on a price or portfolio change, from the clones of its two watch values to
/// the risks it publishes. A copy of `evaluate` in `src/components/health_monitor.rs`, which is private; the
/// `spawn_blocking` hop and the channel send around it are not timed.
pub fn evaluate(
    market_world: &MarketWorld,
    account_world: &AccountWorld,
    price_world: &PriceWorld,
) -> BTreeMap<Risk, Verdict> {
    let mut risks = BTreeMap::new();
    for (user_id, market_id, leg) in
        health::underwater_isolated(account_world, market_world, price_world)
    {
        let closeout =
            LibPerpsRiskResolution::isTakeoverEligible(leg.balance, leg.maintenance_margin);
        if let Some(&owner) = account_world.owners.get(&user_id) {
            let verdict = Verdict::new(closeout, &account_world.legs_of(user_id));
            risks.insert(Risk::isolated(user_id, market_id, owner), verdict);
        }
    }
    for (user_id, account) in health::underwater_cross(account_world, market_world, price_world) {
        let closeout =
            LibPerpsRiskResolution::isTakeoverEligible(account.balance, account.maintenance_margin);
        if let Some(&owner) = account_world.owners.get(&user_id) {
            let verdict = Verdict::new(closeout, &account_world.legs_of(user_id));
            risks.insert(Risk::cross(user_id, owner), verdict);
        }
    }
    risks
}

impl Liq {
    /// The liquidator's state from the population.
    pub fn load(recs: &[Rec], block: u64) -> Self {
        load_world(recs, block)
    }

    /// One evaluation of the health monitor: both watch values cloned, then `evaluate`.
    pub fn detect(&self, prices: &Option<PriceWorld>) -> BTreeMap<Risk, Verdict> {
        let (market_world, account_world) = black_box(&self.portfolio).clone().expect("portfolio");
        let price_world = black_box(prices).clone().expect("prices");
        evaluate(&market_world, &account_world, &price_world)
    }

    /// `run_price_indexer`'s part of a price transaction: decode each oracle log of the batch, update the
    /// world, then publish one clone of it. `world` is the indexer's own copy.
    pub fn apply(
        world: &mut PriceWorld,
        published: &mut Option<PriceWorld>,
        logs: &[RpcLog],
        block: u64,
    ) {
        let mut any = false;
        for log in logs {
            let trigger = Trigger::new(block, log.log_index.unwrap_or(0));
            if let Ok(event) = PriceEvent::try_from(log) {
                world.update(event, trigger);
                any = true;
            }
        }
        if any {
            *published = Some(world.clone());
        }
    }
}
