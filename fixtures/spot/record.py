#!/usr/bin/env python3
"""Writes fills.json: spot orders sent to an anvil fork of mainnet, each with its logs and the contracts' numbers after it.

See README.md for how to run it. Only the fork is written to. `anvil` and `cast` (Foundry) must be on the PATH.
"""

import json
import pathlib
import random
import signal
import subprocess
import sys
import time
import urllib.request

RPC = "http://127.0.0.1:18545"
BLOCK = 30_539_000
SPOT = "0x1f92be734731e28f52c20ab0baa73db7cbf521f8"
TOKENS = "0x07dce641354bbbc93c785f86971ad9f78f676bd5"
ORDERS = "0xe03c1d5081eb2d0e6bfd62a949c5b12efa44f2cd"
FEES = "0x11541dc387b9c307043ea732127df92b80bab52b"
REGISTRY = "0x1238991cac4e65902c08213e79909a9c813eebc3"
ORACLE = "0x8fc4d0cf74cdf595254cb763d4c05d38df0e9503"
AUTHORITY = "0x1bee39c01907e3018b7ec2021cf73f70541b36cc"
TRACKED = {SPOT, TOKENS, ORDERS, FEES, REGISTRY}
USDC = "0xe436820ba0c69702c1d3e601d421c0ef38262739"
XAUT = "0xce0bedda8404d209e09da8bd8f979d7d29bbeeee"
WETH = "0x37a7e904d4ba502970f50cdf68acb2053fe5202b"
DECIMALS = {USDC: 6, XAUT: 6, WETH: 18}
# market: (base, the least order in steps, step size, step price)
MARKETS = {32769: (XAUT, 25, 10**14, 10**16), 32770: (WETH, 5, 10**15, 10**16)}
USERS = ["0x" + f"{i:02x}" * 20 for i in (0xC1, 0xC2, 0xC3)]
# `AccountNotRegistered(address)`: a view was asked of an address without a user id, which holds nothing.
UNREGISTERED = "0xa3f7445d"
LOCKED = 0xEEA6A807E93A08E0B2BED492C293A8D43DCBC9AD5D70A12C725DA334EEE35600
ENVELOPE = 0xD7E90E8846003412BAB1F0330000000000000000000000000000000000000000


def rpc(calls):
    body = [dict(jsonrpc="2.0", id=i, method=m, params=p) for i, (m, p) in enumerate(calls)]
    request = urllib.request.Request(RPC, json.dumps(body).encode(), {"content-type": "application/json"})
    answers = json.load(urllib.request.urlopen(request, timeout=120))
    return [a.get("result", a.get("error")) for a in sorted(answers, key=lambda a: a["id"])]


def one(method, *params):
    return rpc([(method, list(params))])[0]


def cast(*args):
    return subprocess.run(["cast", *args], check=True, capture_output=True, text=True).stdout.strip()


SELECTORS = {}


def encode(signature, *args):
    if signature not in SELECTORS:
        SELECTORS[signature] = cast("sig", signature)
    word = lambda a: (int(a, 16) if isinstance(a, str) else int(a)) % 2**256
    return SELECTORS[signature] + "".join(f"{word(a):064x}" for a in args)


def number(result, signed=True):
    if not isinstance(result, str):
        if str(result.get("data")).startswith(UNREGISTERED):
            return 0
        sys.exit(f"a view failed: {result}")
    n = int(result, 16)
    return n - 2**256 if signed and n >= 2**255 else n


class Fork:
    def __init__(self):
        self.now = int(one("eth_getBlockByNumber", "latest", False)["timestamp"], 16)
        self.txs = []
        self.last = {}
        self.refused = {}

    def send(self, sender, to, data, note=None):
        """Sends a call; with a `note`, keeps its logs and the numbers after it. False when it reverts."""
        # The clock stands still: the fork's oracle prices are never written again, and would go stale.
        answer = one("anvil_setNextBlockTimestamp", self.now)
        if isinstance(answer, dict):
            sys.exit(f"the clock: {answer}")
        tx = {"from": sender, "to": to, "data": data, "gas": hex(20_000_000), "gasPrice": hex(10**9)}
        tried = one("eth_call", tx, "latest")
        if isinstance(tried, dict):
            why = str(tried.get("data") or tried.get("message"))[:10]
            if note is None:
                sys.exit(f"setup call to {to} failed: {tried}")
            self.refused[why] = self.refused.get(why, 0) + 1
            return False
        sent = one("eth_sendTransaction", tx)
        if not isinstance(sent, str):
            sys.exit(f"not sent: {sent}")
        while (receipt := one("eth_getTransactionReceipt", sent)) is None:
            time.sleep(0.01)
        if receipt["status"] != "0x1":
            sys.exit(f"mined and reverted: {note}")
        logs = [
            {"address": log["address"], "topics": log["topics"], "data": log["data"]}
            for log in receipt["logs"]
            if log["address"].lower() in TRACKED
        ]
        if note is not None:
            self.txs.append({"what": note, "logs": logs, "after": self.changed()})
        return True

    def numbers(self):
        asks = []
        for user in USERS:
            for token in DECIMALS:
                name = f"{user} {token}"
                pair = lambda s: encode(f"{s}(address,address)", user, token)
                asks += [
                    (f"{name} stored", TOKENS, pair("getStoredBalance"), True),
                    (f"{name} balance", SPOT, pair("getProjectedBalance"), True),
                    (f"{name} locked", SPOT, pair("getTotalLockedBalance"), False),
                    (f"{name} available", SPOT, pair("getProjectedAvailableBalance"), True),
                ]
        for token in DECIMALS:
            fees = encode("getTotalFeesCollected(address,address)", SPOT, token)
            builder = encode("getBuilderFeesAccumulatedByProtocol(address,uint16,address)", SPOT, self.builder, token)
            held = encode("balanceOf(address)", TOKENS)
            asks += [
                (f"{token} fees", FEES, fees, False),
                (f"{token} builder", FEES, builder, False),
                (f"{token} held", token, held, False),
            ]
        calls = [("eth_call", [{"to": to, "data": data}, "latest"]) for _, to, data, _ in asks]
        calls += [("eth_getStorageAt", [SPOT, slot, "latest"]) for slot in self.slots.values()]
        answers = rpc(calls)
        out = {name: str(number(a, signed)) for (name, _, _, signed), a in zip(asks, answers)}
        for name, a in zip(self.slots, answers[len(asks) :]):
            out[name] = str(number(a, False))
        return out

    def changed(self):
        """The numbers that are not what they were after the last transaction kept."""
        now = self.numbers()
        out = {k: v for k, v in now.items() if self.last.get(k) != v}
        self.last = now
        return out


def lock_slots(ids):
    """Where the contract stores each lock: the views give the projected one, in spite of their names."""
    slots = {}
    for user, uid in zip(USERS, ids):
        for token in DECIMALS:
            total = cast("index", "uint32", str(uid), hex(LOCKED + 1))
            slots[f"{user} {token} stored_lock"] = cast("index", "address", token, total)
    return slots


def tier(account, maker, taker):
    return encode("updateFeeTier(address,address,((int16,bool),(int16,bool)))", SPOT, account, maker, 1, taker, 1)


def setup(fork):
    one("anvil_autoImpersonateAccount", True)
    # Every caller has every role: `canCall` answers (true, 0). The fee and lock rules are untouched.
    one("anvil_setCode", AUTHORITY, "0x60015f525f60205260405ff3")
    # A rebate needs a taker fee that covers it. The fee manager has recorded a least taker fee of 0, which no
    # call can raise again, so mainnet cannot set a rebate; the fork's record is raised by hand (0, 0, 0, 50).
    one("anvil_setStorageAt", FEES, hex(ENVELOPE | int(SPOT, 16)), "0x" + f"{50 << 48:064x}")
    admin = "0x" + "ad" * 20
    fork.forwarder = "0x" + one("eth_call", {"to": SPOT, "data": encode("trustedForwarder()")}, "latest")[-40:]
    for account in [*USERS, admin, fork.forwarder]:
        one("anvil_setBalance", account, hex(10**20))
    fork.send(admin, FEES, encode("setFeeEnvelope(address,int16,int16)", SPOT, -50, 50))
    fork.send(admin, FEES, encode("registerBuilderCode(address)", "0x" + "b1" * 20))
    fork.builder = number(one("eth_call", {"to": FEES, "data": encode("getNextBuilderId()")}, "latest"))
    fork.slots = {}
    fork.last = {}
    for user in USERS:
        for token, decimals in DECIMALS.items():
            one("anvil_dealERC20", user, token, hex(1_000_000 * 10**decimals))
            fork.send(user, token, encode("approve(address,uint256)", TOKENS, 2**256 - 1))
    fork.first = {k: v for k, v in fork.numbers().items() if k.split()[1] in ("fees", "builder", "held")}
    for user in USERS:
        for token, whole in {USDC: 60_000, XAUT: 12, WETH: 25}.items():
            data = encode("deposit(address,address,uint256)", user, token, whole * 10 ** DECIMALS[token])
            fork.send(user, TOKENS, data, "deposit")
    ids = [
        number(one("eth_call", {"to": REGISTRY, "data": encode("getUserId(address)", u)}, "latest")) for u in USERS
    ]
    for uid in ids:
        fork.send(admin, FEES, encode("approveBuilderFeeByRouter(uint32,uint16,uint16)", uid, fork.builder, 300))
    fork.slots = lock_slots(ids)
    return admin


def middle(market):
    """A tick inside the spread, so that no order of the fork meets one of mainnet's; the oracle's when none rests."""
    ask = lambda to, data: number(one("eth_call", {"to": to, "data": data}, "latest")) // 10**16
    best = "getBestPrice(address,uint16,uint8,uint64)"
    bid, offer = (ask(ORDERS, encode(best, SPOT, market, side, 10**16)) for side in (0, 1))
    print(f"market {market}: best bid {bid}, best offer {offer}")
    if (bid, offer) == (0, 0):
        return ask(ORACLE, encode("fetchSpotFeedPrice(uint16)", market))
    if offer - bid < 20:
        sys.exit("the spread is too narrow to trade inside it: take another block")
    return (bid + offer) // 2


def place(fork, rng, market, user, mid):
    _, least, _, _ = MARKETS[market]
    side = rng.randrange(2)
    # Makers sit two to four ticks from the middle on their own side, takers reach over all of them.
    kind = rng.choice(["post", "post", "take", "take", "limit"])
    away = rng.randint(1, 4)
    tick = mid - away if side == 0 else mid + away
    if kind != "post":
        tick = mid + 4 if side == 0 else mid - 4
    steps = least * rng.randint(1, 12) + rng.randint(0, 9)
    tif = 3 if kind == "take" else 0
    builder_fee = rng.choice([0, 0, 25, 300])
    builder = fork.builder if builder_fee else 0
    params = [market, steps, tick, 0, side, rng.randrange(3), 1, kind == "post", 0, tif, 1, builder]
    signature = "placeOrder((uint16,uint32,uint24,uint16,uint8,uint8,uint8,bool,bool,uint8,uint8,uint16))"
    # As the router sends it: the builder fee and the sender follow the call.
    data = encode(signature, *params) + f"{builder_fee:04x}" + user[2:]
    note = f"{kind} {'buy' if side == 0 else 'sell'} {steps} at {tick} in {market}, builder fee {builder_fee}"
    return fork.send(fork.forwarder, SPOT, data, note)


def main():
    out = pathlib.Path(__file__).with_name("fills.json")
    anvil = subprocess.Popen(
        ["anvil", "--fork-url", sys.argv[1], "--fork-block-number", str(BLOCK), "--port", "18545", "--silent"]
    )
    try:
        for _ in range(100):
            try:
                one("eth_blockNumber")
                break
            except OSError:
                time.sleep(0.2)
        fork = Fork()
        admin = setup(fork)
        mids = {m: middle(m) for m in MARKETS}
        rng = random.Random(1)
        resting = []
        for n in range(200):
            user = rng.choice(USERS)
            market = rng.choice(list(MARKETS))
            action = rng.random()
            if n % 6 == 0:
                maker = [-50, 35, -20, 0, 300, -50, 35][n // 6 % 7]
                fork.send(admin, FEES, tier(user, maker, rng.choice([50, 300])), f"maker fee {maker}")
            elif action < 0.12 and resting:
                owner, market, order = resting.pop(rng.randrange(len(resting)))
                fork.send(owner, SPOT, encode("cancelOrder((uint16,uint40))", market, order), "cancel")
            elif action < 0.16:
                token = rng.choice(list(DECIMALS))
                amount = rng.randint(1, 10 ** DECIMALS[token])
                fork.send(user, TOKENS, encode("withdraw(address,address,uint256)", user, token, amount), "withdraw")
            elif place(fork, rng, market, user, mids[market]):
                for log in fork.txs[-1]["logs"]:
                    if log["address"].lower() == ORDERS and log["topics"][0] == PLACED:
                        wide = int(log["topics"][3], 16)
                        if wide & 1:
                            resting.append((user, market, wide >> 1))
        head = json.dumps({"block": BLOCK, "users": USERS, "first": fork.first})
        txs = ",\n".join(json.dumps(tx, separators=(",", ":")) for tx in fork.txs)
        out.write_text(f'{head[:-1]}, "txs": [\n{txs}\n]}}\n')
        print(f"{len(fork.txs)} transactions kept, refused by the contracts: {fork.refused}")
    finally:
        # An interrupt, so that it keeps what it fetched for the next run.
        anvil.send_signal(signal.SIGINT)
        anvil.wait()


PLACED = None

if __name__ == "__main__":
    PLACED = cast(
        "keccak",
        "PlaceOrder(address,uint16,uint56,(uint16,uint32,uint24,uint16,uint8,uint8,uint8,bool,bool,uint8,uint8,uint16),"
        "(int16,int16,uint16))",
    )
    main()
