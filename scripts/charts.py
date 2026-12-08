#!/usr/bin/env python3
"""Draws the charts of the documents into docs/img/ as PNG, in matplotlib's hand-drawn style.

    python3 -m venv .venv && .venv/bin/pip install matplotlib
    .venv/bin/python scripts/charts.py

Every number below is copied from the audit document named beside it. Change the document and this file
together: nothing here measures anything. The tables in the documents stay the exact record; a chart on a
log axis shows orders of magnitude, not third digits.
"""

from pathlib import Path

import matplotlib

matplotlib.use("agg")
import matplotlib.pyplot as plt  # noqa: E402
from matplotlib.ticker import FuncFormatter, NullFormatter  # noqa: E402

OUT = Path(__file__).resolve().parent.parent / "docs" / "img"

# One colour per program, the same in every chart (checked for colour-blind separation on this surface).
INDEXER, LIQUIDATOR, GO = "#2a78d6", "#eb6834", "#1baf7a"
INDEXER_LIGHT = "#86b6ef"  # the same program, its second variant
BEFORE = "#a3a29b"
SURFACE, INK, MUTED = "#fcfcfb", "#0b0b0b", "#52514e"


def duration(us, _pos=None):
    """A duration in microseconds as people write it."""
    if us >= 1000:
        return f"{us / 1000:g} ms"
    if us >= 1:
        return f"{us:g} µs"
    return f"{us * 1000:g} ns"


def figure(width, height, panels=1, sharey=False):
    fig, axes = plt.subplots(1, panels, figsize=(width, height), sharey=sharey, facecolor=SURFACE)
    axes = [axes] if panels == 1 else list(axes)
    for ax in axes:
        ax.set_facecolor(SURFACE)
        ax.spines[["top", "right"]].set_visible(False)
        ax.tick_params(colors=MUTED, labelsize=10)
        for spine in ax.spines.values():
            spine.set_color(MUTED)
    return fig, axes


def save(fig, name, source):
    fig.text(0.01, -0.06, f"Source: {source}", fontsize=8, color=MUTED, ha="left", va="bottom")
    # PNG, not SVG: the sketch style turns every letter into a wobbly path, and an SVG of it is over a megabyte.
    fig.savefig(OUT / f"{name}.png", dpi=150, facecolor=SURFACE, bbox_inches="tight", pad_inches=0.25)
    plt.close(fig)


def log_axis(ax, axis):
    getattr(ax, f"set_{axis}scale")("log")
    target = ax.xaxis if axis == "x" else ax.yaxis
    target.set_major_formatter(FuncFormatter(duration))
    target.set_minor_formatter(NullFormatter())


def state_update():
    # docs/audit/2026-11-state-update-benchmark.md §5, medians in microseconds.
    kinds = [
        ("Deposit or withdrawal", 1.04, 48.5, 2.29),
        ("Oracle price update", 7.46, 2.75, 9.50),
        ("Fill", 1.04, 2.21, 14.3),
        ("Order placed or cancelled\n(90 % of transactions)", 0.375, 1.58, 10.2),
    ]
    fig, (ax,) = figure(9, 4.6)
    for row, (_, ours, liquidator, go) in enumerate(kinds):
        # Each program on its own line of the row: two of them are often within a dot's width of each other.
        for value, colour, lift in ((ours, INDEXER, 0.22), (liquidator, LIQUIDATOR, 0.0), (go, GO, -0.22)):
            ax.plot([0.1, value], [row + lift, row + lift], color="#e6e5e0", lw=1.5, zorder=1)
            ax.scatter(value, row + lift, s=130, color=colour, edgecolor=SURFACE, linewidth=2, zorder=3)
            ax.annotate(duration(value), (value, row + lift), xytext=(10, 0), textcoords="offset points",
                        va="center", fontsize=9, color=INK)
    ax.set_yticks(range(len(kinds)), [kind[0] for kind in kinds], color=INK, fontsize=10)
    ax.set_ylim(-0.6, len(kinds) - 0.4)
    log_axis(ax, "x")
    ax.set_xlim(0.1, 400)
    ax.set_xlabel("median time to apply one transaction (log scale, shorter is better)", color=MUTED, fontsize=10)
    ax.set_title("Applying a transaction to the state", color=INK, fontsize=14, loc="left", pad=34)
    for label, colour in (("this indexer", INDEXER), ("risex-liquidator", LIQUIDATOR), ("Go backend", GO)):
        ax.scatter([], [], s=110, color=colour, label=label)
    ax.legend(frameon=False, fontsize=10, ncol=3, loc="lower left", bbox_to_anchor=(0, 1.0), labelcolor=INK)
    save(fig, "state-update", "docs/audit/2026-11-state-update-benchmark.md, section 5")


def detection():
    # docs/audit/2026-11-state-update-benchmark.md §9.5 a, a2, b; medians in microseconds at 1x, 4x, 16x.
    scales = [1, 4, 16]
    panels = [
        ("A price transaction\n(names every market)", [
            ("wake filter", INDEXER, "-", [7.1, 8.2, 8.5]),
            ("exact recheck", INDEXER_LIGHT, "-", [38.2, 123.7, 444.9]),
            ("risex-liquidator", LIQUIDATOR, "-", [1200, 4950, 21380]),
            ("Go backend", GO, "-", [6200, 27340, 105490]),
        ]),
        ("The largest market\nmoves 5 %", [
            ("wake filter", INDEXER, "-", [368.1, 1510, 6420]),
            ("exact recheck", INDEXER_LIGHT, "-", [556.2, 2280, 9260]),
            ("risex-liquidator", LIQUIDATOR, "-", [1240, 5190, 22120]),
            ("Go backend", GO, "-", [3560, 12100, 46490]),
        ]),
        ("A full pass over\nevery account", [
            ("this indexer (sweep)", INDEXER, "--", [6120, 19260, 77240]),
            ("risex-liquidator", LIQUIDATOR, "-", [1210, 5020, 21930]),
            ("Go backend", GO, "-", [6620, 23620, 93360]),
        ]),
    ]
    fig, axes = figure(12, 4.8, panels=3, sharey=True)
    for ax, (title, series) in zip(axes, panels):
        for label, colour, style, values in series:
            ax.plot(scales, values, style, color=colour, lw=2.2, marker="o", ms=7, mec=SURFACE, mew=1.5, label=label)
            # Two lines that end within a label's height of each other get their labels pushed apart.
            nudge = {"this indexer (sweep)": -9, "Go backend": 5}.get(label, 0) if len(series) == 3 else 0
            ax.annotate(duration(values[-1]), (16, values[-1]), xytext=(8, nudge), textcoords="offset points",
                        va="center", fontsize=9, color=INK)
        ax.set_xscale("log", base=2)
        ax.set_xticks(scales, ["1x", "4x", "16x"])
        ax.set_xlim(0.8, 40)
        ax.set_title(title, color=INK, fontsize=11, loc="left")
        ax.grid(axis="y", color="#e6e5e0", lw=0.8)
    log_axis(axes[0], "y")
    axes[0].set_ylabel("median time (log scale)", color=MUTED, fontsize=10)
    axes[1].set_xlabel("accounts, as a multiple of mainnet's", color=MUTED, fontsize=10)
    handles = {}
    for ax in axes:
        for handle, label in zip(*ax.get_legend_handles_labels()):
            handles.setdefault(label, handle)
    fig.legend(handles.values(), handles.keys(), frameon=False, fontsize=10, ncol=5, loc="upper center",
               bbox_to_anchor=(0.5, 1.08), labelcolor=INK)
    fig.suptitle("Finding the accounts below their margin", color=INK, fontsize=14, x=0.01, ha="left", y=1.16)
    save(fig, "detection", "docs/audit/2026-11-state-update-benchmark.md, section 9.5")


def wake_filter():
    # docs/audit/2026-11-liquidatable-monitor.md §4: units checked for a tick of 0.02 % in the largest market.
    scales = ["1x", "4x", "16x"]
    holders, woken = [1121, 4484, 17936], [3.75, 15, 60]
    fig, (ax,) = figure(7.5, 4.4)
    for at, (every, few) in enumerate(zip(holders, woken)):
        ax.plot([at, at], [few, every], color="#d8d7d1", lw=2, zorder=1)
        ax.scatter(at, every, s=150, color=INDEXER_LIGHT, edgecolor=SURFACE, linewidth=2, zorder=3)
        ax.scatter(at, few, s=150, color=INDEXER, edgecolor=SURFACE, linewidth=2, zorder=3)
        ax.annotate(f"{every:,}", (at, every), xytext=(12, 0), textcoords="offset points", va="center", fontsize=10, color=INK)
        ax.annotate(f"{few:g}", (at, few), xytext=(12, 0), textcoords="offset points", va="center", fontsize=10, color=INK)
    ax.set_yscale("log")
    ax.yaxis.set_major_formatter(FuncFormatter(lambda v, _pos: f"{v:,.0f}"))
    ax.yaxis.set_minor_formatter(NullFormatter())
    ax.set_xticks(range(3), scales)
    ax.set_xlim(-0.5, 2.8)
    ax.set_ylim(1, 60000)
    ax.set_xlabel("accounts, as a multiple of mainnet's", color=MUTED, fontsize=10)
    ax.set_ylabel("units rechecked per tick (log scale)", color=MUTED, fontsize=10)
    ax.set_title("A 0.02 % price tick in the largest market", color=INK, fontsize=14, loc="left")
    ax.scatter([], [], s=110, color=INDEXER_LIGHT, label="exact recheck: every holder")
    ax.scatter([], [], s=110, color=INDEXER, label="wake filter: units the move reached")
    ax.legend(frameon=False, fontsize=10, loc="upper left", labelcolor=INK)
    save(fig, "wake-filter", "docs/audit/2026-11-liquidatable-monitor.md, section 4")


def shards():
    # docs/audit/2026-11-liquidatable-monitor.md §3: 16x accounts, largest market 5 %, until every shard finished.
    threads, measured = [1, 2, 4, 8], [12.5, 6.32, 3.21, 2.36]
    ideal = [measured[0] / n for n in threads]
    fig, (ax,) = figure(7.5, 4.4)
    ax.plot(threads, ideal, "--", color=BEFORE, lw=1.8, label="if time halved with every doubling")
    ax.plot(threads, measured, "-", color=INDEXER, lw=2.4, marker="o", ms=9, mec=SURFACE, mew=2, label="measured")
    for n, ms in zip(threads, measured):
        ax.annotate(f"{ms:g} ms", (n, ms), xytext=(0, 12), textcoords="offset points", ha="center", fontsize=10, color=INK)
    ax.set_xscale("log", base=2)
    ax.set_xticks(threads, ["1 (direct)", "2", "4", "8"])
    ax.set_ylim(0, 14.5)
    ax.set_xlabel("shards", color=MUTED, fontsize=10)
    ax.set_ylabel("time until every shard has finished (ms)", color=MUTED, fontsize=10)
    ax.set_title("More shards, at 16 times mainnet's accounts", color=INK, fontsize=14, loc="left")
    ax.legend(frameon=False, fontsize=10, loc="upper right", labelcolor=INK)
    save(fig, "shards", "docs/audit/2026-11-liquidatable-monitor.md, section 3")


def flush_cost():
    # docs/audit/2026-11-flush-cost.md §5: shred to verdict, live, microseconds, before and after the flush-cost work.
    groups = ["1 shard\nmedian", "2 shards\nmedian", "1 shard\n99th percentile", "2 shards\n99th percentile"]
    # The two shard figures counted a sample for a shard a flush gave nothing (docs/audit/2026-11-shard-handover.md): they
    # are replaced by the control pair's mean on the stamp of one sample per flush, and have no before.
    before, after = [71, None, 1151, None], [55, 159, 703, 863]
    fig, axes = figure(9.5, 4.4, panels=2)
    for ax, span, title in ((axes[0], slice(0, 2), "Median"), (axes[1], slice(2, 4), "99th percentile")):
        labels, was, now = groups[span], before[span], after[span]
        for at, (old, new) in enumerate(zip(was, now)):
            if old is not None:
                ax.bar(at - 0.2, old, 0.36, color=BEFORE)
                ax.annotate(duration(old), (at - 0.2, old), xytext=(0, 5), textcoords="offset points", ha="center", fontsize=10, color=INK)
            ax.bar(at + (0.2 if old is not None else 0), new, 0.36, color=INDEXER)
            ax.annotate(duration(new), (at + (0.2 if old is not None else 0), new), xytext=(0, 5), textcoords="offset points", ha="center", fontsize=10, color=INK)
        ax.set_xticks(range(2), [label.split("\n")[0] for label in labels], color=INK)
        ax.set_ylim(0, max(v for v in (*was, *now) if v is not None) * 1.2)
        ax.yaxis.set_major_formatter(FuncFormatter(duration))
        ax.set_title(title, color=INK, fontsize=11, loc="left")
    axes[0].bar(0, 0, color=BEFORE, label="before")
    axes[0].bar(0, 0, color=INDEXER, label="after plan 25 (2 shards: one sample per flush)")
    fig.legend(*axes[0].get_legend_handles_labels(), frameon=False, fontsize=10, ncol=2, loc="upper right",
               bbox_to_anchor=(0.99, 1.04), labelcolor=INK)
    fig.suptitle("From a shred's arrival to its verdicts, live", color=INK, fontsize=14, x=0.01, ha="left", y=1.02)
    save(fig, "shred-to-verdict", "docs/audit/2026-11-flush-cost.md, section 5")


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    # The sketch style looks for a hand-drawn font and falls back in this order.
    with plt.xkcd(scale=0.6, length=120, randomness=2):
        plt.rcParams["font.family"] = ["xkcd Script", "Humor Sans", "Chalkboard", "Comic Sans MS", "Comic Neue"]
        for chart in (state_update, detection, wake_filter, shards, flush_cost):
            chart()
    print(f"wrote {len(list(OUT.glob('*.png')))} charts to {OUT}")
