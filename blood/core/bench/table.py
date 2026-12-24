"""Prints one row per case from run.sh results: median of the per-round medians."""
import statistics
import sys

times, sums = {}, {}
for line in open(sys.argv[1], encoding="utf-8"):
    who, case, median, _best, check = line.split()
    times.setdefault((case, who), []).append(int(median))
    sums[(case, who)] = check

# Rust cases without one shared name: (shipped code, code with the same wasted work removed).
VARIANTS = {
    "loudness_60s": ("loudness_shipped_60s", "loudness_improved_60s"),
    "live_path_60s": ("live_path_shipped_60s", "live_path_improved_60s"),
    "chunk_text_1mb": ("chunk_text_1mb", "chunk_improved_1mb"),
    "long_30min": ("long_shipped_30min", "long_improved_30min"),
    "long_120min": ("long_shipped_120min", "long_improved_120min"),
}

def ms(case, who):
    runs = times.get((case, who))
    return statistics.median(runs) / 1e6 if runs else None

def show(value):
    return "-" if value is None else f"{value:.3f}"

print("case\trust shipped ms\trust v3 ms\trust v3 same algorithm ms\tblood ms\tvs shipped\tvs same algorithm\toutput")
for case in [c for c, who in times if who == "blood"]:
    shipped_case, same_case = VARIANTS.get(case, (case, case))
    shipped, v3, same, blood = ms(shipped_case, "shipped"), ms(shipped_case, "v3"), ms(same_case, "v3"), ms(case, "blood")
    match = "identical" if sums[(case, "blood")] == sums.get((shipped_case, "shipped")) else "differs"
    print(case, show(shipped), show(v3), show(same), show(blood), f"{shipped / blood:.1f}x", f"{same / blood:.1f}x", match, sep="\t")
