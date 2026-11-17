package liquidation

// The Go liquidation service's detection over the neutral population of benches/detectors, driven by the Rust
// harness over stdin and stdout so that the three programs are timed round by round in one process tree.
//
// Not a test of the service: it is copied into the exported services/liquidation (it needs the unexported
// riskToAction and the package's own detection functions) and run as
//
//	DETECTOR_POP=pop-x1.jsonl DETECTOR_TX=tx.json go test -run TestDetectorServer ./services/liquidation
//
// or as a compiled test binary. Every command is one line, every answer one line, times in nanoseconds taken
// around the call inside this process.

import (
	"bufio"
	"context"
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
	"go.uber.org/zap"

	"github.com/bsx-exchange/boom/shared/chainevent/manager"
	chainmodels "github.com/bsx-exchange/boom/shared/chainevent/models"
	"github.com/bsx-exchange/boom/shared/events"
	"github.com/bsx-exchange/boom/shared/models"
	"github.com/bsx-exchange/boom/shared/portfolio"
	"github.com/shopspring/decimal"
)

// popRec is one line of the population: every record kind's fields, the ones a kind does not have left empty.
type popRec struct {
	Kind            string  `json:"kind"`
	Block           uint64  `json:"block"`
	Scale           int     `json:"scale"`
	ID              uint64  `json:"id"`
	MMFactor        string  `json:"mm_factor"`
	MaxLeverage     int     `json:"max_leverage"`
	StepSize        uint64  `json:"step_size"`
	StepPrice       uint64  `json:"step_price"`
	Funding         string  `json:"funding"`
	Mark            *string `json:"mark"`
	User            uint32  `json:"user"`
	Owner           string  `json:"owner"`
	Stored          *string `json:"stored"`
	Pnl             string  `json:"pnl"`
	Legs            int     `json:"legs"`
	Market          uint16  `json:"market"`
	Size            string  `json:"size"`
	Quote           string  `json:"quote"`
	LastFunding     string  `json:"last_funding"`
	Leverage        int     `json:"leverage"`
	MarginMode      int     `json:"margin_mode"`
	IsolatedBalance string  `json:"isolated_balance"`
	GapBid          string  `json:"gap_bid"`
	GapAsk          string  `json:"gap_ask"`
	Side            int     `json:"side"`
	Tick            uint32  `json:"tick"`
	OpenSteps       uint32  `json:"open_steps"`
	ReduceOnly      bool    `json:"reduce_only"`
	FeePpm          int16   `json:"fee_ppm"`
	Seq             uint16  `json:"seq"`
	Price           string  `json:"price"`
}

type txSample struct {
	Market uint16 `json:"market"`
	Mark   string `json:"mark"`
}

// txRec is the recorded price transaction: the OracleData samples in log order and the marks before it.
type txRec struct {
	Block   uint64            `json:"block"`
	Samples []txSample        `json:"samples"`
	Before  map[string]string `json:"marks_before"`
}

func bigOf(s string) *big.Int {
	if s == "" {
		return new(big.Int)
	}
	n, ok := new(big.Int).SetString(s, 10)
	if !ok {
		panic("bad integer " + s)
	}
	return n
}

func wadOf(n int) *big.Int { return new(big.Int).Mul(big.NewInt(int64(n)), big.NewInt(1e18)) }

// detector is the service's state as the liquidation service builds it, filled from the population.
type detector struct {
	portfolios *portfolio.PortfolioManager
	orders     *manager.OrderManager
	marks      *manager.MarkPriceManager
	configs    *manager.MarketConfigManager
	gaps       *manager.GapReplayManager

	tx        txRec
	marketIDs []int64
	before    chainmodels.MasterSnapshot
	owners    map[string]models.Address // lowercase hex -> address
	crossAcc  []string                  // owners holding a cross position, sorted
}

func snapshotOf(name string, data any) chainmodels.MasterSnapshot {
	s, err := chainmodels.NewJSONSnapshot(name, data, 0, nil)
	if err != nil {
		panic(err)
	}
	return chainmodels.MasterSnapshot{Data: map[string]chainmodels.Snapshot{name: s}}
}

func load(popPath, txPath string) *detector {
	d := &detector{owners: map[string]models.Address{}}
	raw, err := os.ReadFile(txPath)
	if err != nil {
		panic(err)
	}
	if err := json.Unmarshal(raw, &d.tx); err != nil {
		panic(err)
	}
	seen := map[uint16]bool{}
	for _, s := range d.tx.Samples {
		if !seen[s.Market] {
			seen[s.Market] = true
			d.marketIDs = append(d.marketIDs, int64(s.Market))
		}
	}
	sort.Slice(d.marketIDs, func(i, j int) bool { return d.marketIDs[i] < d.marketIDs[j] })

	file, err := os.Open(popPath)
	if err != nil {
		panic(err)
	}
	defer file.Close()
	scanner := bufio.NewScanner(file)
	scanner.Buffer(make([]byte, 1<<20), 1<<26)

	var (
		marketConfigs []chainmodels.MarketConfig
		markSnaps     []manager.MarkPriceSnapshot
		fundings      = map[int64]string{}
		accounts      = map[string]*portfolio.PortfolioSnapshot{}
		ownerOf       = map[uint32]string{}
		orders        []*chainmodels.Order
		gaps          = map[manager.GapKey]manager.RestingGaps{}
		steps         = map[uint16][2]uint64{}
		crossOwners   = map[string]bool{}
	)
	for scanner.Scan() {
		var r popRec
		if err := json.Unmarshal(scanner.Bytes(), &r); err != nil {
			panic(err)
		}
		switch r.Kind {
		case "market":
			marketConfigs = append(marketConfigs, chainmodels.MarketConfig{
				MarketID:                int64(r.ID),
				Quote:                   make([]byte, 20),
				StepSize:                new(big.Int).SetUint64(r.StepSize),
				StepPrice:               new(big.Int).SetUint64(r.StepPrice),
				MaintenanceMarginFactor: decimal.NewFromBigInt(bigOf(r.MMFactor), 0),
				MaxLeverage:             wadOf(r.MaxLeverage),
				Unlocked:                true,
			})
			steps[uint16(r.ID)] = [2]uint64{r.StepSize, r.StepPrice}
			fundings[int64(r.ID)] = r.Funding
			if r.Mark != nil {
				markSnaps = append(markSnaps, manager.MarkPriceSnapshot{MarketID: int64(r.ID), Price: *r.Mark})
			}
		case "account":
			ownerOf[r.User] = strings.ToLower(r.Owner)
			// The service holds a portfolio for every account that deposited or traded: those with a view.
			if r.Stored != nil {
				balance := new(big.Int).Add(bigOf(*r.Stored), bigOf(r.Pnl))
				accounts[strings.ToLower(r.Owner)] = &portfolio.PortfolioSnapshot{
					Account:     common.HexToAddress(r.Owner).Hex(),
					USDCBalance: balance.String(),
					RealizedPNL: "0",
				}
			}
			d.owners[strings.ToLower(r.Owner)] = models.Address(common.HexToAddress(r.Owner))
		case "leg":
			owner := ownerOf[r.User]
			p := accounts[owner]
			if p == nil {
				panic("leg of an account without a view: " + owner)
			}
			leverage := new(big.Int).Mul(big.NewInt(int64(r.Leverage)), big.NewInt(1e18))
			p.Positions = append(p.Positions, portfolio.PositionSnapshot{
				MarketID:            int64(r.Market),
				Size:                r.Size,
				QuoteBalance:        r.Quote,
				AvgEntryPrice:       "0",
				LastFundingPayment:  r.LastFunding,
				MarginMode:          uint8(r.MarginMode),
				Leverage:            leverage.String(),
				IsolatedUSDCBalance: r.IsolatedBalance,
			})
			if r.MarginMode == 0 && bigOf(r.Size).Sign() != 0 {
				crossOwners[owner] = true
			}
			gaps[manager.GapKey{Account: common.HexToAddress(owner), MarketID: int64(r.Market)}] =
				manager.RestingGaps{Bid: bigOf(r.GapBid), Ask: bigOf(r.GapAsk)}
		case "order":
			owner := ownerOf[r.User]
			side := models.SideBuy
			if r.Side == 1 {
				side = models.SideSell
			}
			orders = append(orders, &chainmodels.Order{
				WideOrderID: models.WideOrderID(r.ID),
				Account:     common.HexToAddress(owner).Bytes(),
				MarketID:    int64(r.Market),
				Side:        side,
				Price:       bigOf(r.Price),
				Size:        bigOf(r.Size),
				FilledSize:  new(big.Int),
				Status:      models.StatusOpen,
				ReduceOnly:  r.ReduceOnly,
			})
		}
	}
	if err := scanner.Err(); err != nil {
		panic(err)
	}
	for owner := range crossOwners {
		d.crossAcc = append(d.crossAcc, owner)
	}
	sort.Strings(d.crossAcc)

	ctx := context.Background()
	logger := zap.NewNop()
	perps := common.HexToAddress("0x53f10facfc8965750494e6965f5d6da39b41d852") // the real one: order events of any other protocol are dropped

	d.configs = manager.NewMarketConfigManager(logger)
	mustApply(d.configs.ApplySnapshot(ctx, snapshotOf("market_config", marketConfigs)))

	d.marks = manager.NewMarkPriceManager()
	d.before = snapshotOf("mark_prices", markSnaps)
	mustApply(d.marks.ApplySnapshot(ctx, d.before))

	d.portfolios = portfolio.NewPortfolioManager(logger, portfolio.PortfolioManagerConfig{
		MaxLeverageGetter:      func(int64) *big.Int { return wadOf(1) },
		StepPriceGetter:        func(int64) *big.Int { return big.NewInt(1) },
		AccountResolver:        func(models.WideOrderID) common.Address { return common.Address{} },
		PerpsManager:           perps,
		SyntheticMatchesGetter: func(uint64, uint) []events.MatchOrderEventData { return nil },
	})
	list := make([]portfolio.PortfolioSnapshot, 0, len(accounts))
	for _, p := range accounts {
		sort.Slice(p.Positions, func(i, j int) bool { return p.Positions[i].MarketID < p.Positions[j].MarketID })
		list = append(list, *p)
	}
	master := snapshotOf("portfolios", list)
	fund, err := chainmodels.NewJSONSnapshot("accumulated_fundings", fundings, 0, nil)
	if err != nil {
		panic(err)
	}
	master.Data["accumulated_fundings"] = fund
	mustApply(d.portfolios.ApplySnapshot(ctx, master))

	registry := manager.NewAccountRegistryManager(logger)
	books := manager.NewMultiOrderbookManager(manager.MultiOrderbookManagerConfig{
		MarketConfig: d.configs, AccountRegistry: registry, PerpsManager: perps,
	})
	d.orders = manager.NewOrderManager(logger, manager.OrderManagerConfig{
		MarketConfig: d.configs, AccountRegistry: registry, OrderbookManager: books, PerpsManager: perps,
	})
	mustApply(d.orders.ApplySnapshot(ctx, snapshotOf("orders", orders)))

	d.gaps = manager.NewGapReplayManager(logger, manager.GapReplayManagerConfig{
		MarkReplay: manager.NewMarkReplayManager(), Orders: d.orders, Orderbook: books,
		AccountRegistry: registry, MarketConfig: d.configs, PerpsManager: perps,
	})
	d.gaps.Seed(gaps)
	return d
}

func mustApply(ok bool, err error) {
	if err != nil || !ok {
		panic(fmt.Sprint("apply snapshot: ", ok, err))
	}
}

// priceTx is the recorded transaction as the chain-event thread hands it to the managers: its OracleData logs.
func (d *detector) priceTx() chainmodels.OnChainEvent {
	evts := make([]chainmodels.DomainEvent, 0, len(d.tx.Samples))
	for i, s := range d.tx.Samples {
		mark := bigOf(s.Mark)
		evts = append(evts, chainmodels.DomainEvent{LogIndex: uint(i), Message: &events.EventMessage{
			EventType: events.EventTypeOracleData,
			BlockNum:  d.tx.Block,
			Data:      events.OracleDataEventData{MarketID: s.Market, MarkPrice: mark, IndexPrice: mark},
		}})
	}
	return chainmodels.OnChainEvent{
		BlockNum:    d.tx.Block,
		Transaction: &chainmodels.TransactionData{Events: evts},
	}
}

// detect is what runPriceDrivenDetection calls before it acts: the cross and the isolated detection, for the
// markets of the transaction, or for every market when marketIDs is nil (the 15 s cycle's full pass).
func (d *detector) detect(marketIDs []int64) (map[models.Address]LiquidationAction, map[isolatedPositionKey]LiquidationAction) {
	cross := DetectUnhealthyCrossAccounts(marketIDs, d.portfolios, d.orders, d.marks, d.configs, d.gaps)
	isolated := DetectUnhealthyIsolatedPositions(marketIDs, d.portfolios, d.marks, d.configs)
	return cross, isolated
}

func (d *detector) counts() string {
	all := d.portfolios.AllPortfolios()
	legs, isolated := 0, 0
	for _, p := range all {
		for _, pos := range p.Positions {
			if pos.IsEmpty() {
				continue
			}
			legs++
			if pos.IsIsolated() {
				isolated++
			}
		}
	}
	open := 0
	for range d.orders.AllOpenOrders() {
		open++
	}
	return fmt.Sprintf(`{"portfolios":%d,"cross_accounts":%d,"legs":%d,"isolated_legs":%d,"orders":%d,"markets":%d,"marks":%d}`,
		len(all), len(d.portfolios.GetAccountsWithCrossPositions()), legs, isolated, open,
		len(d.configs.GetMarketConfigMap()), len(d.marks.GetMarkPricesByMarket()))
}

func (d *detector) account(owner string) {
	address := d.owners[owner]
	p := d.portfolios.GetPortfolio(address)
	marks, fundings, configs := d.marks.GetMarkPricesByMarket(), d.portfolios.AccumulatedFundings(), d.configs.GetMarketConfigMap()
	evaluateCrossMarginHealth(p, d.orders.GetAccountOrders(address), marks, fundings, configs, d.gaps.AccountGaps(address))
	for _, pos := range p.Positions {
		if pos.IsIsolated() && !pos.IsEmpty() {
			evaluateIsolatedPositionHealth(pos, marks[pos.MarketID], fundings[pos.MarketID], configs[pos.MarketID])
		}
	}
}

func timeIt(f func()) int64 {
	start := time.Now()
	f()
	return time.Since(start).Nanoseconds()
}

func TestDetectorServer(t *testing.T) {
	pop, txPath := os.Getenv("DETECTOR_POP"), os.Getenv("DETECTOR_TX")
	if pop == "" || txPath == "" {
		t.Skip("DETECTOR_POP and DETECTOR_TX name the population; this is the harness's server, not a test")
	}
	d := load(pop, txPath)
	ctx := context.Background()
	out := bufio.NewWriter(os.Stdout)
	say := func(format string, args ...any) {
		fmt.Fprintf(out, "@@ "+format+"\n", args...)
		out.Flush()
	}
	say("ready")
	in := bufio.NewScanner(os.Stdin)
	in.Buffer(make([]byte, 1<<20), 1<<26)
	var sink1 map[models.Address]LiquidationAction
	var sink2 map[isolatedPositionKey]LiquidationAction
	for in.Scan() {
		fields := strings.Fields(in.Text())
		switch fields[0] {
		case "counts":
			say("%s", d.counts())
		case "reset":
			mustApply(d.marks.ApplySnapshot(ctx, d.before))
			// The restore allocates; collect it here so that the next timed call does not pay for it.
			runtime.GC()
			say("ok")
		case "apply":
			tx := d.priceTx()
			say("%d", timeIt(func() { _ = d.marks.OnTransaction(ctx, tx) }))
		case "price", "full", "detect1":
			ids := d.marketIDs
			if fields[0] == "full" {
				ids = nil
			}
			if fields[0] == "detect1" {
				market, _ := strconv.ParseInt(fields[1], 10, 64)
				ids = []int64{market}
			}
			ns := timeIt(func() { sink1, sink2 = d.detect(ids) })
			say("%d %d %d", ns, len(sink1), len(sink2))
		case "setmark":
			// One market's mark set to a price, as one OracleData log would.
			mark := bigOf(fields[2])
			market, _ := strconv.ParseUint(fields[1], 10, 16)
			_ = d.marks.OnTransaction(ctx, chainmodels.OnChainEvent{BlockNum: d.tx.Block, Transaction: &chainmodels.TransactionData{
				Events: []chainmodels.DomainEvent{{Message: &events.EventMessage{
					EventType: events.EventTypeOracleData, BlockNum: d.tx.Block,
					Data: events.OracleDataEventData{MarketID: uint16(market), MarkPrice: mark, IndexPrice: mark},
				}}},
			}})
			say("ok")
		case "flags":
			ids := d.marketIDs
			if len(fields) > 1 && fields[1] == "all" {
				ids = nil
			}
			cross, isolated := d.detect(ids)
			for a, act := range cross {
				say("cross %s %d", strings.ToLower(common.Address(a).Hex()), act)
			}
			for k, act := range isolated {
				say("isolated %s %d %d", strings.ToLower(k.Account.Hex()), k.MarketID, act)
			}
			say("end")
		case "acct":
			times := make([]string, 0, len(fields)-1)
			for _, owner := range fields[1:] {
				best := make([]int64, 5)
				for i := range best {
					best[i] = timeIt(func() { d.account(owner) })
				}
				sort.Slice(best, func(i, j int) bool { return best[i] < best[j] })
				times = append(times, strconv.FormatInt(best[2], 10))
			}
			say("%s", strings.Join(times, " "))
		case "change":
			// One deposit of 1 USDC unit into an account: what the portfolio manager does for an account
			// change that moves no price. The detection it leaves for the next trigger is not run here.
			account := common.Address(d.owners[fields[1]])
			event := func(kind string, data any) chainmodels.OnChainEvent {
				return chainmodels.OnChainEvent{BlockNum: d.tx.Block, Transaction: &chainmodels.TransactionData{
					Events: []chainmodels.DomainEvent{{Message: &events.EventMessage{EventType: kind, BlockNum: d.tx.Block, Data: data}}},
				}}
			}
			deposit := event(events.EventTypeDeposit, events.DepositEventData{Account: account, Amount: big.NewInt(1)})
			withdraw := event(events.EventTypeWithdraw, events.WithdrawEventData{Sender: account, Receiver: account, Amount: big.NewInt(1)})
			ns := timeIt(func() { _ = d.portfolios.OnTransaction(ctx, deposit) })
			_ = d.portfolios.OnTransaction(ctx, withdraw)
			say("%d", ns)
		case "mem":
			runtime.GC()
			var m runtime.MemStats
			runtime.ReadMemStats(&m)
			ps, _ := exec.Command("ps", "-o", "rss=", "-p", strconv.Itoa(os.Getpid())).Output()
			say("heap_inuse_kib %d rss_kib %s", m.HeapInuse/1024, strings.TrimSpace(string(ps)))
		case "quit":
			return
		default:
			say("unknown command %q", fields[0])
		}
	}
	_ = sink1
	_ = sink2
}
