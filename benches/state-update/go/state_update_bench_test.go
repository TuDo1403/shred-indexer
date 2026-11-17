package liquidation

// The Go liquidation service's chain-state managers over the recorded blocks of benches/state-update, driven by the
// Rust harness over stdin and stdout, one round at a time.
//
// The managers are the ones the service wires (service.go): account registry, market config, multi-market order
// book, gap replay, orders, portfolios and mark prices, called in that order for each transaction as the event
// thread calls them. Their start state is built from the neutral population's anchor file through their own
// ApplySnapshot, so it holds what the population holds and no more: no oracle-mark replay state, no Stork prices,
// no RLP loss manager (see the results document). The logs are turned into events by the service's own
// topic map and events.FormatEvent, before the timer starts, as its subscriber does before the managers run.
//
//	DETECTOR_POP=pop-anchor.jsonl DETECTOR_BLOCKS=blocks.jsonl go test -run TestStateUpdateServer ./services/liquidation
//
// Commands, one line each: `round` (restore the start state, replay every block, answer with the round's
// nanoseconds, the number of manager errors, then one time per transaction), `dump <file>` (the state the last
// round ended in), `mem` (heap and resident size), `quit`.

import (
	"bufio"
	"context"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/big"
	"os"
	"os/exec"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/shopspring/decimal"
	"go.uber.org/zap"

	"github.com/bsx-exchange/boom/shared/chainevent"
	"github.com/bsx-exchange/boom/shared/chainevent/manager"
	chainmodels "github.com/bsx-exchange/boom/shared/chainevent/models"
	"github.com/bsx-exchange/boom/shared/chainsubscriber"
	"github.com/bsx-exchange/boom/shared/events"
	"github.com/bsx-exchange/boom/shared/models"
	"github.com/bsx-exchange/boom/shared/portfolio"
)

type blockLog struct {
	Address string   `json:"address"`
	Topics  []string `json:"topics"`
	Data    string   `json:"data"`
	Index   uint     `json:"index"`
}

type blockTx struct {
	Index uint       `json:"index"`
	Hash  string     `json:"hash"`
	Kind  int        `json:"kind"`
	Logs  []blockLog `json:"logs"`
}

type blockRec struct {
	Block     uint64    `json:"block"`
	Timestamp int64     `json:"timestamp"`
	Txs       []blockTx `json:"txs"`
}

// replayTx is a transaction as the managers receive it.
type replayTx struct {
	event chainmodels.OnChainEvent
	kind  int
}

type replayBlock struct {
	txs []replayTx
	end chainmodels.OnChainEvent
}

type updater struct {
	appliers []interface {
		ApplySnapshot(context.Context, chainmodels.MasterSnapshot) (bool, error)
	}
	chain      []chainevent.Manager
	master     chainmodels.MasterSnapshot
	blocks     []replayBlock
	portfolios *portfolio.PortfolioManager
	orders     *manager.OrderManager
	marks      *manager.MarkPriceManager
	registry   *manager.AccountRegistryManager
	skipped    int
}

type levelSnap struct {
	Price      string   `json:"price"`
	Quantity   string   `json:"quantity"`
	OrderCount int32    `json:"order_count"`
	OrderIDs   []uint64 `json:"order_ids,omitempty"`
}

type orderSnap struct {
	PriceKey  string `json:"price_key"`
	Side      int    `json:"side"`
	Remaining string `json:"remaining"`
	Owner     string `json:"owner,omitempty"`
}

type bookSnap struct {
	Bids   []*levelSnap          `json:"bids"`
	Asks   []*levelSnap          `json:"asks"`
	Orders map[uint64]*orderSnap `json:"orders"`
}

func buildUpdater(popPath, blocksPath string) *updater {
	u := &updater{}
	logger := zap.NewNop()
	perps := common.HexToAddress("0x0000000000000000000000000000000000000001")

	var (
		marketConfigs []chainmodels.MarketConfig
		markSnaps     []manager.MarkPriceSnapshot
		fundings      = map[int64]string{}
		accounts      = map[string]*portfolio.PortfolioSnapshot{}
		ownerOf       = map[uint32]string{}
		registry      []map[string]any
		orders        []*chainmodels.Order
		gaps          []map[string]any
		books         = map[int64]*bookSnap{}
		bids          = map[int64]map[string]*levelSnap{}
		asks          = map[int64]map[string]*levelSnap{}
	)
	file, err := os.Open(popPath)
	if err != nil {
		panic(err)
	}
	defer file.Close()
	scanner := bufio.NewScanner(file)
	scanner.Buffer(make([]byte, 1<<20), 1<<26)
	for scanner.Scan() {
		var r popRec
		if err := json.Unmarshal(scanner.Bytes(), &r); err != nil {
			panic(err)
		}
		switch r.Kind {
		case "market":
			marketConfigs = append(marketConfigs, chainmodels.MarketConfig{
				MarketID: int64(r.ID), Quote: make([]byte, 20),
				StepSize: new(big.Int).SetUint64(r.StepSize), StepPrice: new(big.Int).SetUint64(r.StepPrice),
				MaintenanceMarginFactor: decimal.NewFromBigInt(bigOf(r.MMFactor), 0),
				MaxLeverage:             wadOf(r.MaxLeverage), Unlocked: true,
			})
			fundings[int64(r.ID)] = r.Funding
			if r.Mark != nil {
				markSnaps = append(markSnaps, manager.MarkPriceSnapshot{MarketID: int64(r.ID), Price: *r.Mark})
			}
			books[int64(r.ID)] = &bookSnap{Bids: []*levelSnap{}, Asks: []*levelSnap{}, Orders: map[uint64]*orderSnap{}}
			bids[int64(r.ID)], asks[int64(r.ID)] = map[string]*levelSnap{}, map[string]*levelSnap{}
		case "account":
			owner := strings.ToLower(r.Owner)
			ownerOf[r.User] = owner
			registry = append(registry, map[string]any{"address": common.HexToAddress(r.Owner).Hex(), "user_id": r.User})
			if r.Stored != nil {
				balance := new(big.Int).Add(bigOf(*r.Stored), bigOf(r.Pnl))
				accounts[owner] = &portfolio.PortfolioSnapshot{
					Account: common.HexToAddress(r.Owner).Hex(), USDCBalance: balance.String(), RealizedPNL: "0",
				}
			}
		case "leg":
			p := accounts[ownerOf[r.User]]
			p.Positions = append(p.Positions, portfolio.PositionSnapshot{
				MarketID: int64(r.Market), Size: r.Size, QuoteBalance: r.Quote, AvgEntryPrice: "0",
				LastFundingPayment: r.LastFunding, MarginMode: uint8(r.MarginMode),
				Leverage:            new(big.Int).Mul(big.NewInt(int64(r.Leverage)), big.NewInt(1e18)).String(),
				IsolatedUSDCBalance: r.IsolatedBalance,
			})
			gaps = append(gaps, map[string]any{
				"account": common.HexToAddress(ownerOf[r.User]).Hex(), "market_id": r.Market, "bid": r.GapBid, "ask": r.GapAsk,
			})
		case "order":
			owner := ownerOf[r.User]
			wide := r.ID<<1 | 1
			side := models.SideBuy
			if r.Side == 1 {
				side = models.SideSell
			}
			orders = append(orders, &chainmodels.Order{
				WideOrderID: models.WideOrderID(wide), Account: common.HexToAddress(owner).Bytes(),
				MarketID: int64(r.Market), Side: side, Price: bigOf(r.Price), Size: bigOf(r.Size),
				FilledSize: new(big.Int), Status: models.StatusOpen, ReduceOnly: r.ReduceOnly,
			})
			levels := bids
			if r.Side == 1 {
				levels = asks
			}
			level := levels[int64(r.Market)][r.Price]
			if level == nil {
				level = &levelSnap{Price: r.Price, Quantity: "0"}
				levels[int64(r.Market)][r.Price] = level
			}
			level.Quantity = new(big.Int).Add(bigOf(level.Quantity), bigOf(r.Size)).String()
			level.OrderCount++
			level.OrderIDs = append(level.OrderIDs, wide)
			books[int64(r.Market)].Orders[wide] = &orderSnap{
				PriceKey: r.Price, Side: r.Side, Remaining: r.Size, Owner: common.HexToAddress(owner).Hex(),
			}
		}
	}
	for id, b := range books {
		for _, l := range bids[id] {
			b.Bids = append(b.Bids, l)
		}
		for _, l := range asks[id] {
			b.Asks = append(b.Asks, l)
		}
	}
	for _, p := range accounts {
		sort.Slice(p.Positions, func(i, j int) bool { return p.Positions[i].MarketID < p.Positions[j].MarketID })
	}
	list := make([]portfolio.PortfolioSnapshot, 0, len(accounts))
	for _, p := range accounts {
		list = append(list, *p)
	}

	u.master = chainmodels.MasterSnapshot{Data: map[string]chainmodels.Snapshot{}}
	add := func(name string, data any) {
		s, err := chainmodels.NewJSONSnapshot(name, data, 0, nil)
		if err != nil {
			panic(err)
		}
		u.master.Data[name] = s
	}
	add("account_registry", registry)
	add("market_config", marketConfigs)
	add("orderbook", map[string]any{"markets": books})
	add("gap_replay", gaps)
	add("orders", orders)
	add("portfolios", list)
	add("accumulated_fundings", fundings)
	add("mark_prices", markSnaps)

	configs := manager.NewMarketConfigManager(logger)
	u.registry = manager.NewAccountRegistryManager(logger)
	book := manager.NewMultiOrderbookManager(manager.MultiOrderbookManagerConfig{
		MarketConfig: configs, AccountRegistry: u.registry, PerpsManager: perps,
	})
	u.orders = manager.NewOrderManager(logger, manager.OrderManagerConfig{
		MarketConfig: configs, AccountRegistry: u.registry, OrderbookManager: book, PerpsManager: perps,
	})
	replay := manager.NewMarkReplayManager()
	gapManager := manager.NewGapReplayManager(logger, manager.GapReplayManagerConfig{
		MarkReplay: replay, Orders: u.orders, Orderbook: book, AccountRegistry: u.registry,
		MarketConfig: configs, PerpsManager: perps,
	})
	u.portfolios = portfolio.NewPortfolioManager(logger, portfolio.PortfolioManagerConfig{
		MaxLeverageGetter:      configs.GetMaxLeverage,
		StepPriceGetter:        configs.GetStepPrice,
		AccountResolver:        u.registry.GetAddressFromWideOrderID,
		SyntheticMatchesGetter: book.GetSyntheticMatchesForEvent,
		PerpsManager:           perps,
		MakerFillGap:           gapManager.MakerFillGap,
	})
	u.marks = manager.NewMarkPriceManager()
	type applier = interface {
		ApplySnapshot(context.Context, chainmodels.MasterSnapshot) (bool, error)
	}
	u.appliers = []applier{u.registry, configs, book, replay, gapManager, u.orders, u.portfolios, u.marks}
	u.chain = []chainevent.Manager{u.registry, configs, book, gapManager, u.orders, u.portfolios, u.marks}

	// The recorded blocks as events.
	contracts, err := events.NewContracts()
	if err != nil {
		panic(err)
	}
	topics, err := chainsubscriber.BuildCombinedTopicMap(logger)
	if err != nil {
		panic(err)
	}
	bf, err := os.Open(blocksPath)
	if err != nil {
		panic(err)
	}
	defer bf.Close()
	bs := bufio.NewScanner(bf)
	bs.Buffer(make([]byte, 1<<20), 1<<28)
	for bs.Scan() {
		var b blockRec
		if err := json.Unmarshal(bs.Bytes(), &b); err != nil {
			panic(err)
		}
		blockTime := time.Unix(b.Timestamp, 0)
		rb := replayBlock{end: chainmodels.OnChainEvent{
			BlockNum: b.Block, BlockTime: blockTime,
			BlockEnd: &chainmodels.BlockMetadata{BlockNum: b.Block, BlockTime: blockTime},
		}}
		for _, t := range b.Txs {
			tx := &chainmodels.TransactionData{TxHash: common.HexToHash(t.Hash), TxIndex: t.Index}
			for _, l := range t.Logs {
				log := types.Log{Address: common.HexToAddress(l.Address), BlockNumber: b.Block, TxHash: tx.TxHash, TxIndex: t.Index, Index: l.Index}
				for _, topic := range l.Topics {
					log.Topics = append(log.Topics, common.HexToHash(topic))
				}
				log.Data, _ = hex.DecodeString(strings.TrimPrefix(l.Data, "0x"))
				eventType, ok := topics[log.Topics[0]]
				if !ok {
					u.skipped++
					continue
				}
				msg, err := events.FormatEvent(log, eventType, contracts)
				if err != nil {
					u.skipped++
					continue
				}
				tx.Events = append(tx.Events, chainmodels.DomainEvent{LogIndex: log.Index, Message: msg})
			}
			rb.txs = append(rb.txs, replayTx{kind: t.Kind, event: chainmodels.OnChainEvent{BlockNum: b.Block, BlockTime: blockTime, Transaction: tx}})
		}
		u.blocks = append(u.blocks, rb)
	}
	return u
}

func (u *updater) restore(ctx context.Context) {
	for _, a := range u.appliers {
		if _, err := a.ApplySnapshot(ctx, u.master); err != nil {
			panic(err)
		}
	}
}

// round replays every block and returns the round's time, the manager errors and one time per transaction.
func (u *updater) round(ctx context.Context) (int64, int, []int64) {
	u.restore(ctx)
	runtime.GC()
	var times []int64
	errs := 0
	began := time.Now()
	for _, b := range u.blocks {
		for _, t := range b.txs {
			start := time.Now()
			for _, m := range u.chain {
				if err := m.OnTransaction(ctx, t.event); err != nil {
					errs++
				}
			}
			times = append(times, time.Since(start).Nanoseconds())
		}
		for _, m := range u.chain {
			_ = m.OnTransaction(ctx, b.end)
		}
	}
	return time.Since(began).Nanoseconds(), errs, times
}

func (u *updater) dump(path string) {
	f, err := os.Create(path)
	if err != nil {
		panic(err)
	}
	defer f.Close()
	w := bufio.NewWriter(f)
	defer w.Flush()
	enc := json.NewEncoder(w)
	for account, p := range u.portfolios.AllPortfolios() {
		positions := []map[string]any{}
		for _, pos := range p.Positions {
			positions = append(positions, map[string]any{
				"market": pos.MarketID, "size": pos.Size.String(), "quote": pos.QuoteBalance.String(),
				"last_funding": pos.LastFundingPayment.String(), "mode": uint8(pos.MarginMode),
				"leverage": pos.Leverage.String(), "isolated": pos.IsolatedUSDCBalance.String(),
			})
		}
		_ = enc.Encode(map[string]any{
			"kind": "portfolio", "owner": strings.ToLower(common.Address(account).Hex()),
			"balance": decimal.Decimal(p.USDCBalance).BigInt().String(), "positions": positions,
		})
	}
	for o := range u.orders.AllOpenOrders() {
		_ = enc.Encode(map[string]any{
			"kind": "order", "owner": strings.ToLower(common.BytesToAddress(o.Account).Hex()), "market": o.MarketID,
			"side": int(o.Side), "price": o.Price.String(), "open": o.UnfilledSize().String(), "reduce_only": o.ReduceOnly,
		})
	}
	for m, mark := range u.marks.GetMarkPricesByMarket() {
		_ = enc.Encode(map[string]any{"kind": "mark", "market": m, "mark": mark.String()})
	}
	for m, f := range u.portfolios.AccumulatedFundings() {
		_ = enc.Encode(map[string]any{"kind": "funding", "market": m, "funding": f.String()})
	}
}

func TestStateUpdateServer(t *testing.T) {
	pop, blocks := os.Getenv("DETECTOR_POP"), os.Getenv("DETECTOR_BLOCKS")
	if pop == "" || blocks == "" {
		t.Skip("DETECTOR_POP and DETECTOR_BLOCKS name the population and the blocks; this is the harness's server")
	}
	u := buildUpdater(pop, blocks)
	ctx := context.Background()
	out := bufio.NewWriterSize(os.Stdout, 1<<20)
	say := func(format string, args ...any) {
		fmt.Fprintf(out, "@@ "+format+"\n", args...)
		out.Flush()
	}
	say("ready %d events skipped", u.skipped)
	in := bufio.NewScanner(os.Stdin)
	for in.Scan() {
		f := strings.Fields(in.Text())
		switch f[0] {
		case "round":
			total, errs, times := u.round(ctx)
			parts := make([]string, 0, len(times)+2)
			parts = append(parts, strconv.FormatInt(total, 10), strconv.Itoa(errs))
			for _, n := range times {
				parts = append(parts, strconv.FormatInt(n, 10))
			}
			say("%s", strings.Join(parts, " "))
		case "dump":
			u.dump(f[1])
			say("ok")
		case "mem":
			runtime.GC()
			var m runtime.MemStats
			runtime.ReadMemStats(&m)
			ps, _ := exec.Command("ps", "-o", "rss=", "-p", strconv.Itoa(os.Getpid())).Output()
			say("heap_inuse_kib %d rss_kib %s", m.HeapInuse/1024, strings.TrimSpace(string(ps)))
		case "quit":
			return
		default:
			say("unknown command")
		}
	}
}
