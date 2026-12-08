#!/usr/bin/env python3
"""The proof of the account history service against the audit tools (docs/audit/2026-11-account-history.md).

Standard library only. The service must be running over `--log`; `--sealed` is a copy of that log whose open
segment was sealed and indexed, so that the audit tools see the tail the service reads from the open segment.

  api-proof.py timelines  -- 200 accounts paged both ways against `risex-audit index account`
  api-proof.py hashes     -- sampled hashes against `risex-audit index tx`, random hashes absent from both
  api-proof.py state      -- 50 accounts at three points against risex_views over `risex-audit history state-at`

Every subcommand prints one JSON line with its counts and the first differences, and exits 1 on any.
"""
import argparse, json, subprocess, sys, time, urllib.error, urllib.request
from concurrent.futures import ThreadPoolExecutor


def get(api, path):
    """(status, parsed body); a 503 is waited out as its Retry-After says, for at most ten minutes."""
    deadline = time.time() + 600
    while True:
        try:
            with urllib.request.urlopen(api + path, timeout=300) as r:
                return r.status, json.loads(r.read())
        except urllib.error.HTTPError as e:
            body = json.loads(e.read() or b"{}")
            if e.code == 503 and time.time() > deadline:
                raise TimeoutError(f"{path}: still 503 after ten minutes")
            if e.code == 503:
                time.sleep(float(e.headers.get("Retry-After", "1")) * 0.2)
                continue
            return e.code, body


def run(*cmd):
    return subprocess.run(cmd, check=True, capture_output=True, text=True).stdout


def timelines(a):
    users = json.load(open(a.users))
    accounts = users["busiest"] + users["random"]
    giants = {x["user"] for x in accounts if x["txs"] > 1_000_000}
    diffs, checked = [], {"accounts": 0, "txs": 0, "pages": 0}

    def one(x):
        u = x["user"]
        out = json.loads(run(a.audit, "index", "account", "--log", a.sealed, "--user", str(u), "--limit", "1000000000"))
        want = [(t["block"], t["tx"], t["logs"]) for t in out["txs"]]  # newest first
        limit = 500 if u in giants else 50
        problems, pages = [], 0
        for order in ("desc", "asc"):
            seq = want if order == "desc" else want[::-1]
            i, cursor = 0, None
            while True:
                q = f"/v1/accounts/{u}/txs?limit={limit}&order={order}" + (f"&cursor={cursor}" if cursor else "")
                status, page = get(a.api, q)
                pages += 1
                if status != 200:
                    problems.append(f"user {u} {order}: {status} {page}")
                    break
                for t in page["items"]:
                    got = (t["block"], t["tx_index"], t["account_logs"])
                    if i >= len(seq) or got != seq[i]:
                        problems.append(f"user {u} {order}: item {i} is {got}, the audit has {seq[i] if i < len(seq) else None}")
                        break
                    i += 1
                else:
                    cursor = page["next"]
                    if cursor is None:
                        if i != len(seq):
                            problems.append(f"user {u} {order}: {i} items, the audit has {len(seq)}")
                        break
                    continue
                break
        return u, len(want), pages, problems

    with ThreadPoolExecutor(a.workers) as pool:
        for u, n, pages, problems in pool.map(one, accounts):
            checked["accounts"] += 1
            checked["txs"] += n
            checked["pages"] += pages
            diffs += problems
    report = {"what": "timelines", **checked, "giants_paged_by_500": sorted(giants), "differences": len(diffs), "first": diffs[:10]}
    print(json.dumps(report))
    return not diffs


def hashes(a):
    sample = json.load(open(a.hashes))
    diffs = []

    def present(h):
        status, tx = get(a.api, "/v1/txs/" + h["hash"])
        audit = json.loads(run(a.audit, "index", "tx", "--log", a.sealed, "--hash", h["hash"]))
        f = audit["found"]
        ok = status == 200 and f and (tx["block"], tx["tx_index"], tx["hash"]) == (f["block"], f["tx"], h["hash"]) == (h["block"], h["tx"], h["hash"])
        return None if ok else f"{h['hash']}: api {status} {str(tx)[:120]}, audit {f}, log {h['block']}:{h['tx']}"

    def absent(h):
        status, body = get(a.api, "/v1/txs/" + h)
        audit = json.loads(run(a.audit, "index", "tx", "--log", a.sealed, "--hash", h))
        return None if status == 404 and body["error"] == "not_found" and audit["found"] is None else f"{h}: api {status}, audit {audit['found']}"

    with ThreadPoolExecutor(a.workers) as pool:
        diffs += [d for d in pool.map(present, sample["present"]) if d]
        diffs += [d for d in pool.map(absent, sample["absent"]) if d]
    print(json.dumps({"what": "hashes", "present": len(sample["present"]), "absent": len(sample["absent"]), "differences": len(diffs), "first": diffs[:10]}))
    return not diffs


def state(a):
    users = json.load(open(a.users))
    sample = [x["user"] for x in users["random"][:50]]
    points = [(27_060_000, None), (27_062_345, 40), (27_065_797, None)]
    diffs, compared, unregistered = [], 0, 0
    for block, tx in points:
        snap = f"{a.out}/state-{block}-{tx}.snap"
        cmd = [a.audit, "history", "state-at", "--log", a.log, "--block", str(block), "--out-snapshot", snap]
        run(*(cmd + (["--tx", str(tx)] if tx is not None else [])))
        want = {}
        for line in run(a.proof, "view", snap, *map(str, sample)).splitlines():
            row = json.loads(line)
            want[row["user"]] = row

        def one(u):
            q = f"/v1/state/accounts/{u}?block={block}" + (f"&tx={tx}" if tx is not None else "")
            return u, get(a.api, q)

        with ThreadPoolExecutor(a.workers) as pool:
            for u, (status, body) in pool.map(one, sample):
                w = want[u]
                if not w["registered"]:
                    unregistered += 1
                    if status != 404:
                        diffs.append(f"{block}:{tx} user {u} is unregistered there and the api says {status}")
                    continue
                if status != 200:
                    diffs.append(f"{block}:{tx} user {u}: {status} {str(body)[:120]}")
                    continue
                v = body["view"]
                bal = v["balances"] or {}
                got = {
                    "stored": v["stored"],
                    "collateral": bal.get("collateral"),
                    "cross_balance": bal.get("cross_balance"),
                    "free_cross": bal.get("free_cross"),
                    "positions": [[m["market"], m["position"]["size"], m["position"]["quote"]] for m in v["markets"]],
                }
                compared += 1
                for k, g in got.items():
                    if g != w[k]:
                        diffs.append(f"{block}:{tx} user {u} {k}: api {g}, views {w[k]}")
                if (body["as_of"]["block"], body["as_of"]["tx"]) != (block, tx):
                    diffs.append(f"{block}:{tx} user {u} as_of {body['as_of']}")
    print(json.dumps({"what": "state", "points": len(points), "accounts": len(sample), "compared": compared, "unregistered_at_point": unregistered, "differences": len(diffs), "first": diffs[:10]}))
    return not diffs


def main():
    p = argparse.ArgumentParser()
    p.add_argument("what", choices=["timelines", "hashes", "state"])
    p.add_argument("--api", default="http://127.0.0.1:18080")
    p.add_argument("--audit", default="target/release/risex-audit")
    p.add_argument("--proof", default="target/release/examples/proof")
    p.add_argument("--log", default="data/api-work")
    p.add_argument("--sealed", default="data/api-work-sealed")
    p.add_argument("--users", default="data/proof-out/users.json")
    p.add_argument("--hashes", default="data/proof-out/hashes.json")
    p.add_argument("--out", default="data/proof-out")
    p.add_argument("--workers", type=int, default=10)
    a = p.parse_args()
    ok = {"timelines": timelines, "hashes": hashes, "state": state}[a.what](a)
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
