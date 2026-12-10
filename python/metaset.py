import json
import logging
import os
import sys
import time
import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq
from features import BatchEngine, FeatureFrame, PHYS, PhysSpec, Spec, CONFIG as FCFG
from models import LIN_CLIP, LinearFit, Prep
from metastore import HistoryStore

OUT = os.path.join(os.environ.get("LOCALAPPDATA", "."), "daisyloop-ml", "metaset")
CONFIG = {
    "out_path": os.path.join(OUT, "metaset.parquet"),
    "report_path": os.path.join(OUT, "report.json"),
    "full_path": os.path.join(OUT, "full_table.parquet"),
    "budget_bytes": 2_000_000_000,
    "block_s": 900,
    "horizons": [30, 60, 90, 120],
    "series": {"water": "d5next/water/temp", "cpu": "/intelcpu/0/temperature/0", "gpu": "nvml/0/temp"},
    "phys": dict(PHYS, pint=True),
    "phase_channel": "daisyloop/step/phase",
    "step": {"pre_s": 300, "post_s": 900},
    "require": ["water_30", "water_120"],
    "cells": [
        ("water", "water", [30.0, 32.0, 34.0, 36.0, 38.0]),
        ("fan", "fan_rpm", [100.0, 650.0, 1000.0, 1400.0]),
        ("pump", "pump_rpm", [3500.0]),
        ("heat", "p_total", [50.0, 100.0, 200.0, 300.0]),
        ("slope", "water.ewm5.d120", [-0.7, -0.15, 0.15, 0.7]),
        ("mix", "p_gpu_minus_cpu", [-30.0, 30.0]),
    ],
    "strata": {"min_groups": 30, "collapse": ["mix", "slope", "heat", "pump", "fan", "water"]},
    "dedup": {"water": 0.1, "fan_rpm": 50.0, "pump_rpm": 200.0, "p_total": 10.0, "water.ewm5.d120": 0.05, "p_gpu_minus_cpu": 25.0},
    "score": {"lag_s": 30, "fan_rpm": 1460.0 * 0.05, "pump_rpm": 4800.0 * 0.05, "p_total": 40.0, "slope": 0.3, "resid": 0.3, "c_kj_per_k": 11.7, "h": 120},
    "select": {"cap": 100.0, "cap_min": 4.0, "boost_score": 3.0, "score_ref": 3.0, "boost_transient": 2.0, "size_exp": 0.5, "rep_quantile": 0.5, "seed": 0},
    "parquet": {"level": 22, "row_group": 50000, "probe_rows": 20000, "safety": 0.92, "shrink": 0.9, "tries": 6},
    "conformal": {"model": os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "models", "model_deploy.json"),
                  "spec": os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "models", "feature_spec_deploy.json"),
                  "out": os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "models", "conformal_bounds.json"),
                  "alpha": 0.05, "cal_frac": 0.7, "embargo_s": 2700, "onset_w": 50.0, "onset_lag_s": 10, "onset_pad_s": 180, "margin_k": 2.5,
                  "pass_cov": [0.94, 0.96], "pass_onset": 0.90, "kill_onset": 0.85, "pass_width": 0.8, "min_onset_rows": 30},
    "eval": {"holdout": 0.2, "alpha": 1000.0, "seeds": 5, "folds": 5, "min_groups": 5, "min_cell_rows": 30, "ks": ["water", "fan_rpm", "pump_rpm", "p_total"], "ks_max": 0.05, "cover": 0.95, "rmse_tol": 0.05, "targets": ["water_30", "water_120"]},
}
CONFIG["range"] = {"k0": None, "k1": None}
CONFIG["stream"] = None
CONFIG["full_cols"] = None
CONFIG["eval"]["embargo_s"] = 0
CONFIG["eval"]["train_stride"] = 1
CONFIG["compare"] = {"old": os.path.join(OUT, "metaset.parquet"), "targets": ["water_30", "water_120"], "alpha": 1000.0, "pass_gain": 0.10, "report": os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "models", "metaset_full_compare.json")}
FULL = dict(CONFIG, out_path=os.path.join(OUT, "metaset_full.parquet"), report_path=os.path.join(OUT, "report_full.json"), full_path=os.path.join(OUT, "onset_full.parquet"), full_cols=["p_total"],
            stream={"dir": os.path.join(OUT, "stream_full"), "chunk_s": 259200, "warm_s": 21600},
            eval=dict(CONFIG["eval"], holdout=0.3, embargo_s=2700, train_stride=3),
            conformal=dict(CONFIG["conformal"], out=os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "models", "conformal_bounds_full.json")))
FULL_CAP = dict(FULL, out_path=os.path.join(OUT, "metaset_full_cap.parquet"), report_path=os.path.join(OUT, "report_full_cap.json"), select=dict(CONFIG["select"], cap=550.0),
                compare=dict(CONFIG["compare"], report=os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "models", "metaset_full_cap_compare.json")),
                conformal=dict(FULL["conformal"], out=os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "models", "conformal_bounds_full_cap.json")))
KEEP_STATS = ["t", "group", "cell", "stratum"]
DIAG = {"report": os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "models", "w30_diagnosis.json"), "deploy_t": 1578268800, "stride": 3, "alpha": 1000.0,
        "alphas": [30.0, 100.0, 300.0, 1000.0, 3000.0, 10000.0, 30000.0, 100000.0], "powers": [1.0, 0.75, 0.5, 0.25, 0.0], "folds": 5, "gap_s": 2700, "targets": ["water_30", "water_120"],
        "drops": {"none": [], "fx": ["step.fx"], "pump": ["pump_rpm"], "fx_pump": ["step.fx", "pump_rpm"]}, "pass_w30": 0.095, "max_w120": 0.31, "support_q": [0.01, 0.99], "top_coef": 8}


CRITERIA = {
    "c4": "On par with full data (RMSE ratios 0.979 to 1.034 over cuts 0.4, 0.6, 0.8) and with a random subsample of the same size; it does not reliably beat random (cut 0.6: 19 of 20 random seeds better at water_120; cut 0.8 with 20 seeds: 4 of 20 better). Hyperparameters were chosen on the 0.8 holdout. The value of the metaset is size (9.5 % of rows, 19 % of the full table bytes) with coverage of every cell, step rows and weights, not better accuracy. The pass_beats_random flag is a diagnostic, not a claim.",
    "caveats": "The score uses the 120 s target residual for choosing the representative; neighbouring groups share EWMA context; some strata are dominated by one step group.",
}


class Hash:
    @staticmethod
    def uniform(t, seed):
        g = np.uint64(0x9E3779B97F4A7C15)
        with np.errstate(over="ignore"):
            z = t.astype(np.uint64) + g * np.uint64(seed + 1)
            z = (z ^ (z >> np.uint64(30))) * np.uint64(0xBF58476D1CE4E5B9)
            z = (z ^ (z >> np.uint64(27))) * np.uint64(0x94D049BB133111EB)
            z = z ^ (z >> np.uint64(31))
        return (z >> np.uint64(11)).astype(np.float64) / float(1 << 53)


class Selection:
    def __init__(self, idx, weight, n_dup, score, transient, step, cell, stratum, cells, level, cap_eff, counts):
        self.idx, self.weight, self.n_dup, self.score, self.transient, self.step = idx, weight, n_dup, score, transient, step
        self.cell, self.stratum, self.cells, self.level, self.cap_eff, self.counts = cell, stratum, cells, level, cap_eff, counts


class Metaset:
    def __init__(self, cfg=CONFIG, store=None):
        self.cfg = cfg
        self.store = store
        self.fc = {}

    def stream(self, spec, store):
        st = self.cfg["stream"]
        names = spec.outputs()
        sig = json.dumps([names, self.k0, self.T, store.watermark, os.path.getmtime(FCFG["spec_path"]), st["chunk_s"], st["warm_s"]])
        path, info = os.path.join(st["dir"], "F.npy"), os.path.join(st["dir"], "F.json")
        os.makedirs(st["dir"], exist_ok=True)
        if not (os.path.exists(path) and os.path.exists(info) and open(info).read() == sig):
            F = np.lib.format.open_memmap(path, mode="w+", dtype=np.float32, shape=(self.T, len(names)), fortran_order=True)
            eng = BatchEngine(spec)
            for a in range(0, self.T, st["chunk_s"]):
                lo, hi = max(0, a - st["warm_s"]), min(self.T, a + st["chunk_s"])
                v = eng.run(np.asarray(self.X[lo:hi]), self.ix, self.k0 + lo)
                for j, nm in enumerate(names):
                    F[a:hi, j] = v[nm][a - lo:]
                del v
            F.flush()
            del F
            with open(info, "w") as f:
                f.write(sig)
        return names, np.load(path, mmap_mode="r")

    def load(self, meta=None, X=None):
        cfg = self.cfg
        store = self.store or HistoryStore()
        ps = PhysSpec(Spec.load(FCFG["spec_path"]), cfg["phys"])
        spec = ps.build()
        if meta is None:
            if cfg["stream"]:
                want = set(spec.raw_channels()) | set(cfg["series"].values()) | {cfg["phase_channel"]}
                meta, X = store.load(sorted(want), cfg["range"]["k0"], cfg["range"]["k1"])
            else:
                meta, X = store.load()
        self.meta, self.X = meta, X
        self.k0, self.T = meta["k0"], X.shape[0]
        self.ix = {c["channel"]: i for i, c in enumerate(meta["channels"])}
        self.ps = ps
        if cfg["stream"]:
            self.names, self.F = self.stream(spec, store)
        else:
            self.names, self.F, _ = FeatureFrame().compute(spec, X, self.ix, self.k0)
        self.col = {n: i for i, n in enumerate(self.names)}
        self.t = self.k0 + np.arange(self.T, dtype=np.int64)
        self.Y, self.yn = self.targets()
        self.step_mask = self.steps()
        return self

    def feat(self, n):
        if n not in self.fc:
            self.fc[n] = np.asarray(self.F[:, self.col[n]], dtype=np.float64)
        return self.fc[n]

    def take(self, rows, names, dtype=np.float32):
        out = np.empty((len(rows), len(names)), dtype)
        for j, n in enumerate(names):
            out[:, j] = np.asarray(self.F[:, self.col[n]])[rows]
        return out

    def targets(self):
        from features import Ops
        cfg, T = self.cfg, self.T
        cols, names = [], []
        for k, ch in cfg["series"].items():
            s = Ops.ffill(np.asarray(self.X[:, self.ix[ch]], dtype=np.float64), FCFG["ffill_s"], False) if ch in self.ix else np.full(T, np.nan)
            for h in cfg["horizons"]:
                y = np.full(T, np.nan)
                y[: T - h] = s[h:] - s[: T - h]
                cols.append(y.astype(np.float32))
                names.append(f"{k}_{h}")
        return np.column_stack(cols), names

    def steps(self):
        out = np.zeros(self.T, bool)
        ch = self.cfg["phase_channel"]
        if ch not in self.ix:
            return out
        fin = np.isfinite(np.asarray(self.X[:, self.ix[ch]], dtype=np.float64))
        w = self.cfg["step"]
        on = np.flatnonzero(fin)
        if not len(on):
            return out
        gaps = np.flatnonzero(np.diff(on) > 120)
        starts, ends = np.r_[on[0], on[gaps + 1]], np.r_[on[gaps], on[-1]]
        for a, b in zip(starts, ends):
            out[max(0, a - w["pre_s"]): min(self.T, b + w["post_s"])] = True
        return out

    def eligible(self, t_max=None):
        ok = np.isfinite(self.feat("water"))
        for n in self.cfg["require"]:
            ok &= np.isfinite(self.Y[:, self.yn.index(n)])
        if t_max is not None:
            ok &= self.t < t_max - max(self.cfg["horizons"])
        return ok

    def bins(self, rows):
        cols, radix = [], []
        for _, f, edges in self.cfg["cells"]:
            v = self.feat(f)[rows]
            b = np.where(np.isfinite(v), 1 + np.searchsorted(edges, np.nan_to_num(v), side="right"), 0)
            cols.append(b.astype(np.int8))
            radix.append(len(edges) + 2)
        B = np.column_stack(cols)
        code = np.zeros(len(rows), np.int64)
        for j, r in enumerate(radix):
            code = code * r + B[:, j]
        return B, code

    def strata(self, B, group):
        cfg = self.cfg
        names = [c[0] for c in cfg["cells"]]
        radix = np.array([len(c[2]) + 3 for c in cfg["cells"]], np.int64)
        C = B.astype(np.int64)

        def encode(M):
            code = np.zeros(len(M), np.int64)
            for j, r in enumerate(radix):
                code = code * r + M[:, j]
            return code
        for nm in cfg["strata"]["collapse"]:
            _, inv = np.unique(encode(C), return_inverse=True)
            pairs = np.unique(np.column_stack([inv, group]), axis=0)
            ng = np.bincount(pairs[:, 0], minlength=inv.max() + 1)
            C[ng[inv] < cfg["strata"]["min_groups"], names.index(nm)] = radix[names.index(nm)] - 1
        return encode(C)

    def components(self, rows):
        s = self.cfg["score"]
        lag = s["lag_s"]

        def change(n):
            v = self.feat(n)
            d = np.full(self.T, np.nan)
            d[lag:] = np.abs(v[lag:] - v[:-lag])
            return d
        comp = np.column_stack([
            change("fan_rpm") / s["fan_rpm"], change("pump_rpm") / s["pump_rpm"], np.abs(self.feat("p_total.ewm5.d30")) / s["p_total"],
            np.abs(self.feat("water.ewm5.d120")) / s["slope"],
            np.abs(self.Y[:, self.yn.index(f"water_{s['h']}")] - self.feat("p_excess") * s["h"] / (s["c_kj_per_k"] * 1000.0)) / s["resid"],
        ])
        return np.nan_to_num(comp[rows], nan=0.0, posinf=0.0, neginf=0.0)

    def dedup(self, rows, step):
        q = self.cfg["dedup"]
        keys = []
        for f, d in q.items():
            v = self.feat(f)[rows]
            keys.append(np.where(np.isfinite(v), np.floor(np.nan_to_num(v) / d), -1e9).astype(np.int64))
        keys.append((self.t[rows] // self.cfg["block_s"]).astype(np.int64))
        keys.append(np.where(step, self.t[rows], 0).astype(np.int64))
        K = np.column_stack(keys)
        return K

    def representatives(self, rows, score, step):
        K = self.dedup(rows, step)
        order = np.lexsort((self.t[rows], score) + tuple(K[:, j] for j in range(K.shape[1] - 1, -1, -1)))
        Ks = K[order]
        new = np.r_[True, (Ks[1:] != Ks[:-1]).any(1)]
        first = np.flatnonzero(new)
        n = np.diff(np.r_[first, len(order)])
        pos = first + np.floor((n - 1) * self.cfg["select"]["rep_quantile"]).astype(np.int64)
        return order[pos], n

    @staticmethod
    def inclusion(b, cap):
        if len(b) <= cap:
            return np.ones(len(b))
        lo, hi = 0.0, cap / b.min() + 1.0
        for _ in range(60):
            m = 0.5 * (lo + hi)
            if np.minimum(1.0, m * b).sum() > cap:
                hi = m
            else:
                lo = m
        return np.minimum(1.0, 0.5 * (lo + hi) * b)

    def probabilities(self, code, boost, fixed, cap):
        p = np.ones(len(code))
        free = np.flatnonzero(~fixed)
        order = free[np.argsort(code[free], kind="stable")]
        cs = code[order]
        cut = np.r_[0, np.flatnonzero(cs[1:] != cs[:-1]) + 1, len(order)]
        for a, b in zip(cut[:-1], cut[1:]):
            ids = order[a:b]
            p[ids] = self.inclusion(boost[ids], cap)
        return p

    def build(self, t_max=None, level=None, rows_max=None):
        cfg = self.cfg
        sc = cfg["select"]
        rows = np.flatnonzero(self.eligible(t_max))
        comp = self.components(rows)
        score = comp.sum(1)
        transient = (comp[:, :4] >= 1.0).any(1)
        step = self.step_mask[rows]
        rep, n_dup = self.representatives(rows, score, step)
        idx = rows[rep]
        sc_r, tr_r, st_r = score[rep], transient[rep], step[rep]
        B, code = self.bins(idx)
        boost = (1.0 + sc["boost_score"] * np.minimum(sc_r / sc["score_ref"], 1.0) + sc["boost_transient"] * tr_r) * n_dup.astype(np.float64) ** sc["size_exp"]
        u = Hash.uniform(self.t[idx], sc["seed"])
        n_fixed = int(st_r.sum())

        def draw(lv):
            cap = max(sc["cap_min"], sc["cap"] * lv)
            return cap, self.probabilities(code, boost, st_r, cap)
        if level is None:
            level = 1.0
            if rows_max is not None and draw(1.0)[1].sum() > rows_max:
                lo, hi = 0.0, 1.0
                for _ in range(30):
                    m = 0.5 * (lo + hi)
                    if draw(m)[1].sum() > rows_max:
                        hi = m
                    else:
                        lo = m
                level = lo
        cap, p = draw(level)
        keep = u < p
        sel = np.flatnonzero(keep)
        _, cnt = np.unique(self.bins(rows)[1], return_counts=True)
        counts = {"eligible": int(len(rows)), "reps": int(len(idx)), "kept": int(len(sel)), "fixed": n_fixed, "expected": float(p.sum()), "cells": int(len(cnt))}
        if level < 1.0:
            w = (n_dup[sel] / p[sel]).astype(np.float64)
            counts["ks"] = {}
            for n in cfg["eval"]["ks"]:
                x, r = self.feat(n)[idx[sel]].astype(np.float64), self.feat(n)[rows].astype(np.float64)
                m = np.isfinite(x)
                counts["ks"][n] = Evaluator.ks(x[m], w[m], r[np.isfinite(r)])
        return Selection(idx[sel], (n_dup[sel] / p[sel]).astype(np.float32), n_dup[sel].astype(np.int32), sc_r[sel].astype(np.float32), tr_r[sel], st_r[sel], code[sel], self.strata(B[sel], self.t[idx[sel]] // cfg["block_s"]), B[sel], level, cap, counts)

    def assemble(self, sel=None):
        cfg = self.cfg
        if sel is None:
            idx = np.arange(self.T)
            n = self.T
            cols = {"t": self.t, "group": (self.t // cfg["block_s"]).astype(np.int32), "cell": np.zeros(n, np.int64), "stratum": np.zeros(n, np.int64), "weight": np.ones(n, np.float32)}
            if cfg["full_cols"]:
                for nm in cfg["full_cols"]:
                    cols["f_" + nm] = self.feat(nm).astype(np.float32)
                return pa.table({k: pa.array(v) for k, v in cols.items()}).replace_schema_metadata({"metaset": json.dumps({"k0": self.k0, "names": cfg["full_cols"]})})
        else:
            idx = sel.idx
            cols = {"t": self.t[idx], "group": (self.t[idx] // cfg["block_s"]).astype(np.int32), "cell": sel.cell, "stratum": sel.stratum, "weight": sel.weight}
            for j, (nm, _, _) in enumerate(cfg["cells"]):
                cols["c_" + nm] = sel.cells[:, j]
            cols["n_dup"], cols["score"], cols["transient"], cols["step"] = sel.n_dup, sel.score, sel.transient.astype(np.int8), sel.step.astype(np.int8)
        for j, nm in enumerate(self.yn):
            cols["y_" + nm] = self.Y[idx, j]
        ph = cfg["phase_channel"]
        cols["step_phase"] = np.asarray(self.X[idx, self.ix[ph]], dtype=np.float32) if ph in self.ix else np.full(len(idx), np.nan, np.float32)
        Fi = self.take(idx, self.names)
        for j, nm in enumerate(self.names):
            cols["f_" + nm] = Fi[:, j]
        meta = {"k0": self.k0, "names": self.names, "targets": self.yn, "cells": [[a, b, c] for a, b, c in cfg["cells"]], "block_s": cfg["block_s"]}
        if sel is not None:
            meta.update({"level": sel.level, "cap": sel.cap_eff, "select": cfg["select"], "dedup": cfg["dedup"], "counts": sel.counts})
        return pa.table({k: pa.array(v) for k, v in cols.items()}).replace_schema_metadata({"metaset": json.dumps(meta)})

    def write(self, table, path):
        pc = self.cfg["parquet"]
        os.makedirs(os.path.dirname(path), exist_ok=True)
        ids = [c for c in table.column_names if c in ("group", "cell", "stratum", "n_dup", "transient", "step") or c.startswith("c_")]
        enc = {c: "BYTE_STREAM_SPLIT" for c in table.column_names if table.schema.field(c).type in (pa.float32(), pa.float64()) or c == "t"}
        enc.pop("t", None)
        pq.write_table(table, path, compression="zstd", compression_level=pc["level"], row_group_size=pc["row_group"], use_dictionary=ids,
                       column_encoding=enc, write_statistics=[c for c in KEEP_STATS if c in table.column_names] or False)
        return os.path.getsize(path)

    def probe(self, table):
        pc = self.cfg["parquet"]
        n = min(pc["probe_rows"], table.num_rows)
        take = np.sort(np.random.default_rng(0).choice(table.num_rows, n, replace=False))
        tmp = self.cfg["out_path"] + ".probe"
        size = self.write(table.take(pa.array(take)), tmp)
        os.remove(tmp)
        return size / n

    def run(self, t_max=None, path=None):
        cfg = self.cfg
        pc = cfg["parquet"]
        path = path or cfg["out_path"]
        sel = self.build(t_max)
        per_row = self.probe(self.assemble(sel))
        rows_max = int(cfg["budget_bytes"] * pc["safety"] / per_row)
        info = {"bytes_per_row_probe": per_row, "rows_max": rows_max}
        for _ in range(pc["tries"]):
            sel = self.build(t_max, rows_max=rows_max)
            size = self.write(self.assemble(sel), path)
            info.update({"size": size, "level": sel.level, "counts": sel.counts})
            if size <= cfg["budget_bytes"]:
                bad = {k: round(v, 4) for k, v in sel.counts.get("ks", {}).items() if v > cfg["eval"]["ks_max"]}
                if bad:
                    logging.warning("metaset budget level %.4f: weighted KS above %s against all eligible rows: %s", sel.level, cfg["eval"]["ks_max"], bad)
                return sel, info
            rows_max = int(rows_max * pc["shrink"])
        raise RuntimeError(f"cannot fit {cfg['budget_bytes']} bytes, last size {size}")


class RidgeFit:
    def __init__(self, prep, f, free):
        self.prep, self.f, self.free = prep, f, free

    def __call__(self, X):
        return self.f.predict(self.prep.z(np.asarray(X, dtype=np.float64), LIN_CLIP, self.free))


class Evaluator:
    def __init__(self, ms):
        self.ms, self.cfg = ms, ms.cfg["eval"]

    @staticmethod
    def ks(x, w, ref):
        ref = np.sort(ref)
        o = np.argsort(x)
        xs, cw = x[o], np.cumsum(w[o], dtype=np.float64) / w.sum(dtype=np.float64)
        pts = np.unique(np.concatenate([xs, ref]))
        at = np.searchsorted(xs, pts, side="right")
        fm = np.where(at > 0, cw[np.maximum(at - 1, 0)], 0.0)
        return float(np.abs(fm - np.searchsorted(ref, pts, side="right") / len(ref)).max())

    def structure(self, path, sel_rows):
        from sklearn.model_selection import StratifiedGroupKFold
        ms, cfg = self.ms, self.cfg
        t = pq.read_table(path, columns=["t", "group", "cell", "stratum", "weight"] + ["f_" + n for n in cfg["ks"]]).to_pandas()
        out = {"rows": int(len(t))}
        full = np.flatnonzero(ms.eligible())
        _, code_full = ms.bins(full)
        cf, nf = np.unique(code_full, return_counts=True)
        need = set(cf[nf >= cfg["min_cell_rows"]].tolist())
        have = set(t["cell"].unique().tolist())
        out["cells_full"], out["cells_ge30"], out["cells_ge30_present"] = int(len(cf)), len(need), len(need & have)
        gcount = t.groupby("stratum")["group"].nunique()
        big = set(gcount[gcount >= cfg["min_groups"]].index.tolist())
        out["strata"], out["strata_ge5_groups"] = int(len(gcount)), len(big)
        cov = []
        sgk = StratifiedGroupKFold(cfg["folds"], shuffle=True, random_state=0)
        for tr, te in sgk.split(t, t["stratum"], t["group"]):
            cov.append(len(big & set(t["stratum"].iloc[te].unique().tolist())) / max(len(big), 1))
        out["fold_coverage"] = cov
        ks = {}
        for n in cfg["ks"]:
            x = t["f_" + n].to_numpy(np.float64)
            r = ms.feat(n)[full]
            m = np.isfinite(x)
            ks[n] = self.ks(x[m], t["weight"].to_numpy(np.float64)[m], r[np.isfinite(r)])
        out["ks"] = ks
        out["pass"] = {"c2": out["cells_ge30"] == out["cells_ge30_present"], "c3": min(cov) >= cfg["cover"], "c5": max(ks.values()) <= cfg["ks_max"]}
        return out

    def backbone(self):
        ps = self.ms.ps
        names = [n for n in dict.fromkeys(ps.names()) if not n.startswith(("ph.fx", "ph.gf", "ph.px", "ph.pg"))]
        return names, np.array([n == "ph.pl" or n.endswith("*pl") for n in names])

    @staticmethod
    def ridge(X, free, w, y, total, alpha):
        w = np.asarray(w, dtype=np.float64) * (total / np.sum(w))
        ok = np.isfinite(X)
        n = np.maximum((ok * w[:, None]).sum(0), 1e-12)
        mean = (np.where(ok, X, 0.0) * w[:, None]).sum(0) / n
        std = np.sqrt((np.where(ok, (X - mean) ** 2, 0.0) * w[:, None]).sum(0) / n)
        prep = Prep([])
        prep.mean, prep.std = mean, np.where(std < 1e-9, 1.0, std)
        return RidgeFit(prep, LinearFit("ridge", {"alpha": alpha}).fit(prep.z(X, LIN_CLIP, free), y, w), free)

    @staticmethod
    def ess(w):
        w = np.asarray(w, dtype=np.float64)
        return float(w.sum() ** 2 / (w ** 2).sum()) if len(w) else 0.0

    def fit_rmse(self, feats, free, rows, w, y, test, ytest, total):
        ms = self.ms
        pred = self.ridge(ms.take(rows, feats, np.float64), free, w, y, total, self.cfg["alpha"])
        return float(np.sqrt(np.mean((pred(ms.take(test, feats, np.float64)) - ytest) ** 2)))

    def holdout(self, t_cut):
        ms, cfg = self.ms, self.cfg
        feats, free = self.backbone()
        t_fit = t_cut - cfg["embargo_s"]
        sel = ms.build(t_fit)
        train = np.flatnonzero(ms.eligible(t_fit))
        test = np.flatnonzero(ms.eligible() & (ms.t >= t_cut))
        res_stride = cfg["train_stride"]
        tr_s = train[::res_stride]
        res = {"train_rows": int(len(train)), "meta_rows": int(len(sel.idx)), "meta_ess": self.ess(sel.weight), "test_rows": int(len(test)), "embargo_s": cfg["embargo_s"], "train_stride": res_stride, "targets": {}}
        rng = np.random.default_rng(0)
        for tg in cfg["targets"]:
            j = ms.yn.index(tg)
            yt = ms.Y[test, j].astype(np.float64)
            tot = float(len(train))
            full = self.fit_rmse(feats, free, tr_s, np.ones(len(tr_s)), ms.Y[tr_s, j].astype(np.float64), test, yt, tot)
            meta = self.fit_rmse(feats, free, sel.idx, sel.weight, ms.Y[sel.idx, j].astype(np.float64), test, yt, tot)
            rand = []
            for s in range(cfg["seeds"]):
                r = np.sort(np.random.default_rng(s).choice(train, len(sel.idx), replace=False))
                rand.append(self.fit_rmse(feats, free, r, np.ones(len(r)), ms.Y[r, j].astype(np.float64), test, yt, tot))
            persist = float(np.sqrt(np.mean(yt ** 2)))
            res["targets"][tg] = {"full": full, "meta": meta, "random_median": float(np.median(rand)), "random": rand, "persistence": persist, "meta_over_full": meta / full,
                                  "pass_within": meta <= (1 + cfg["rmse_tol"]) * full, "pass_beats_random": meta < float(np.median(rand))}
        res["pass"] = {"c4": all(v["pass_within"] and v["pass_beats_random"] for v in res["targets"].values())}
        return res

    def cut(self):
        return self.ms.k0 + int((1 - self.cfg["holdout"]) * (self.ms.T - 1))

    def deployed(self, get):
        from drift import Model
        m = Model(self.ms.cfg["conformal"]["model"])
        step = Conformal(self.ms.cfg).step_fx(Frame(get))
        F = np.column_stack([step if n == "step.fx" else get(n) for n in m.feat]).astype(np.float64)
        return m, F, np.array([n in m.m.get("free", []) for n in m.feat])

    def compare(self):
        ms, cfg = self.ms, self.ms.cfg["compare"]
        t_cut = self.cut()
        t_fit = t_cut - self.cfg["embargo_s"]
        test = np.flatnonzero(ms.eligible() & (ms.t >= t_cut))
        sel = ms.build(t_fit)
        old = pq.read_table(cfg["old"]).to_pandas()
        m, Ft, free = self.deployed(lambda n: ms.F[:, ms.col[n]][test])
        arms = {"old": (m, self.deployed(lambda n: old["f_" + n].to_numpy(np.float64))[1], old, old["weight"].to_numpy(np.float64)),
                "new": (m, self.deployed(lambda n: ms.F[:, ms.col[n]][sel.idx])[1], None, sel.weight.astype(np.float64))}
        out = {"cut_t": int(t_cut), "embargo_s": self.cfg["embargo_s"], "test_rows": int(len(test)), "alpha": cfg["alpha"], "arms": {k: {"rows": int(len(a[3])), "ess": self.ess(a[3]), "t_min": int(old["t"].min() if k == "old" else ms.t[sel.idx].min()), "t_max": int(old["t"].max() if k == "old" else ms.t[sel.idx].max())} for k, a in arms.items()}, "targets": {}}
        for tg in cfg["targets"]:
            h, j = int(tg.split("_")[1]), ms.yn.index(tg)
            yt = ms.Y[test, j].astype(np.float64)
            res = {"persistence": float(np.sqrt(np.mean(yt ** 2))), "deployed_json": float(np.sqrt(np.mean((m.parts(Ft)[0][h][0] - yt) ** 2)))}
            for k, (mm, F, tab, w) in arms.items():
                y = (tab["y_" + tg].to_numpy(np.float64) if tab is not None else ms.Y[sel.idx, j].astype(np.float64)) + mm.term(F, h)
                ok = np.isfinite(y)
                pred = self.ridge(F[ok], free, w[ok], y[ok], float(w[ok].sum()), cfg["alpha"])
                err = pred(Ft) - mm.term(Ft, h) - yt
                res[k] = float(np.sqrt(np.mean(err ** 2)))
            res["gain"] = 1.0 - res["new"] / res["old"]
            res["verdict"] = "pass" if res["gain"] >= cfg["pass_gain"] else "kill" if res["gain"] <= 0 else "borderline"
            out["targets"][tg] = res
        out["verdict"] = out["targets"]["water_120"]["verdict"]
        return out

    def run(self):
        ms, cfg = self.ms, self.ms.cfg
        t0 = time.time()
        sel, info = ms.run()
        rep = {"build": info, "size_ok": info["size"] <= cfg["budget_bytes"], "full_rows": int(ms.T), "kept_over_full": len(sel.idx) / ms.T,
               "kept_over_eligible": len(sel.idx) / info["counts"]["eligible"], "weight_sum": float(sel.weight.sum(dtype=np.float64))}
        rep["criteria"] = CRITERIA
        if "ks" in info["counts"]:
            rep["budget_level"], rep["budget_ks"] = info["level"], info["counts"]["ks"]
        rep["structure"] = self.structure(cfg["out_path"], sel.idx)
        rep["holdout"] = self.holdout(self.cut())
        rep["seconds"] = time.time() - t0
        os.makedirs(os.path.dirname(cfg["report_path"]), exist_ok=True)
        with open(cfg["report_path"], "w") as f:
            json.dump(rep, f, indent=1)
        return rep


class Frame:
    def __init__(self, get):
        self.get = get

    def __getitem__(self, k):
        return self.get(k[2:])


class Conformal:
    def __init__(self, cfg=CONFIG):
        self.cfg, self.c = cfg, cfg["conformal"]

    @staticmethod
    def wquant(x, w, q):
        o = np.argsort(x)
        cw = np.cumsum(w[o], dtype=np.float64)
        return float(x[o][min(np.searchsorted(cw, q * cw[-1]), len(x) - 1)])

    @staticmethod
    def split_quant(x, w, alpha):
        n = len(x)
        return Conformal.wquant(x, w, min(1.0, (1 - alpha) * (1 + 1.0 / n)))

    def step_fx(self, T):
        nd = {n["name"]: n for n in json.load(open(self.c["spec"]))["nodes"]}
        fm = (T["f_fan_rpm"] * nd["step.fr"]["p"]["c"]) ** nd["step.fm"]["p"]["e"]
        pf = nd["step.pf"]["p"]["coef"][0] * (T["f_pump_rpm"] * nd["step.pr"]["p"]["c"]) + nd["step.pf"]["p"]["off"]
        return fm * pf * (T["f_water"] + nd["step.wt"]["p"]["off"])

    def forecasts(self, T):
        from drift import Model
        m = Model(self.c["model"])
        F = np.column_stack([self.step_fx(T) if n == "step.fx" else T["f_" + n] for n in m.feat]).astype(np.float64)
        parts, primary = m.parts(F)
        return {h: p[0] for h, p in parts.items()}, primary

    def onset(self, t, path):
        c = self.c
        f = pq.read_table(path, columns=["t", "f_p_total"]).to_pandas()
        ft, fp = f["t"].to_numpy(np.int64), f["f_p_total"].to_numpy(np.float64)
        lag = c["onset_lag_s"]
        ok = np.isfinite(fp[lag:]) & np.isfinite(fp[:-lag]) & (ft[lag:] - ft[:-lag] == lag)
        step = ft[lag:][ok & (fp[lag:] - fp[:-lag] > c["onset_w"])]
        if not len(step):
            return np.zeros(len(t), bool), 0
        gaps = np.flatnonzero(np.diff(step) > 2 * c["onset_pad_s"])
        ev = step[np.r_[0, gaps + 1]]
        i = np.searchsorted(ev, t)
        near = np.minimum(np.abs(t - ev[np.clip(i, 0, len(ev) - 1)]), np.abs(t - ev[np.clip(i - 1, 0, len(ev) - 1)]))
        return near <= c["onset_pad_s"], int(len(ev))

    def run(self, path=None, full_path=None, write=True):
        c, ecfg = self.c, self.cfg
        path = path or ecfg["out_path"]
        T = pq.read_table(path).to_pandas()
        T = T.sort_values("t").reset_index(drop=True)
        fc, primary = self.forecasts(T)
        t = T["t"].to_numpy(np.int64)
        w = T["weight"].to_numpy(np.float64)
        cut = t.min() + c["cal_frac"] * (t.max() - t.min())
        cal = t < cut
        ev = t >= cut + c["embargo_s"]
        on, n_ev = self.onset(t, full_path or ecfg["full_path"])
        out = {"rows": int(len(t)), "cut_t": float(cut), "cal_rows": int(cal.sum()), "eval_rows": int(ev.sum()), "onset_events": n_ev, "alpha": c["alpha"], "margin_k": c["margin_k"], "horizons": {}}
        for h, f in fc.items():
            y = T[f"y_water_{h}"].to_numpy(np.float64)
            r = y - f
            ok = np.isfinite(r) & primary
            ca, e = ok & cal, ok & ev
            q = self.split_quant(r[ca], w[ca], c["alpha"])
            qu = self.split_quant(r[ca], np.ones(ca.sum()), c["alpha"])
            hit = r <= q
            eo = e & on
            cov = lambda m, ww: float((hit[m] * ww[m]).sum() / ww[m].sum()) if m.any() else None
            out["horizons"][str(h)] = {"q_weighted": q, "q_unweighted": qu, "eval_n": int(e.sum()), "onset_n": int(eo.sum()), "onset_weight_share": float(w[eo].sum() / w[e].sum()),
                                       "cov_all": cov(e, w), "cov_onset": cov(eo, w), "cov_off": cov(e & ~on, w), "cov_all_unw": cov(e, np.ones(len(w))), "cov_onset_unw": cov(eo, np.ones(len(w))),
                                       "width_over_margin": q / c["margin_k"], "ess_cal": Evaluator.ess(w[ca]), "ess_eval": Evaluator.ess(w[e]), "ess_onset": Evaluator.ess(w[eo]), "rmse_cal": float(np.sqrt(np.average(r[ca] ** 2, weights=w[ca]))), "rmse_eval": float(np.sqrt(np.average(r[e] ** 2, weights=w[e])))}
        out["verdict"] = self.verdict(out["horizons"])
        if write:
            with open(c["out"], "w") as fh:
                json.dump(out, fh, indent=1)
        return out

    def verdict(self, H):
        c = self.c
        v = list(H.values())
        if any(x["cov_onset"] is None or x["onset_n"] < c["min_onset_rows"] for x in v):
            return "insufficient-data"
        if any(x["cov_onset"] < c["kill_onset"] for x in v):
            return "kill"
        good = all(c["pass_cov"][0] <= x["cov_all"] <= c["pass_cov"][1] and x["cov_onset"] >= c["pass_onset"] and x["width_over_margin"] <= c["pass_width"] for x in v)
        return "pass" if good else "borderline"


class Diagnosis:
    def __init__(self, cfg=FULL_CAP, dcfg=DIAG):
        self.cfg, self.d = cfg, dcfg

    def load(self):
        st = self.cfg["stream"]
        names = json.loads(open(os.path.join(st["dir"], "F.json")).read())[0]
        ms = Metaset(self.cfg)
        ms.stream = lambda spec, store: (names, np.load(os.path.join(st["dir"], "F.npy"), mmap_mode="r"))
        self.ms = ms.load()
        self.ev = Evaluator(ms)
        return self

    def arm(self, F, w, t, ys, total):
        return {"F": F, "w": np.asarray(w, dtype=np.float64), "t": np.asarray(t), "y": ys, "total": float(total)}

    def prepare(self):
        ms, ev, d = self.ms, self.ev, self.d
        self.t_cut = ev.cut()
        t_fit = self.t_cut - ev.cfg["embargo_s"]
        self.test = np.flatnonzero(ms.eligible() & (ms.t >= self.t_cut))
        sel = ms.build(t_fit)
        self.sel = sel
        self.m, self.Ft, self.free = ev.deployed(lambda n: ms.F[:, ms.col[n]][self.test])
        old = pq.read_table(self.ev.ms.cfg["compare"]["old"]).to_pandas()
        self.old = old
        self.hs = {tg: int(tg.split("_")[1]) for tg in d["targets"]}
        self.yt = {tg: ms.Y[self.test, ms.yn.index(tg)].astype(np.float64) for tg in d["targets"]}
        self.tt = {tg: self.m.term(self.Ft, h) for tg, h in self.hs.items()}
        full = np.flatnonzero(ms.eligible(t_fit))
        tr = full[:: d["stride"]]
        def rows_arm(rows, w, total):
            F = ev.deployed(lambda n: ms.F[:, ms.col[n]][rows])[1]
            return self.arm(F, w, ms.t[rows], {tg: ms.Y[rows, ms.yn.index(tg)].astype(np.float64) + self.m.term(F, h) for tg, h in self.hs.items()}, total)
        Fo = ev.deployed(lambda n: old["f_" + n].to_numpy(np.float64))[1]
        wo = old["weight"].to_numpy(np.float64)
        self.arms = {"old": self.arm(Fo, wo, old["t"].to_numpy(), {tg: old["y_" + tg].to_numpy(np.float64) + self.m.term(Fo, h) for tg, h in self.hs.items()}, wo.sum()),
                     "new": rows_arm(sel.idx, sel.weight, sel.weight.astype(np.float64).sum()),
                     "all": rows_arm(tr, np.ones(len(tr)), len(full))}
        return self

    def zero(self, X, drop):
        if not drop:
            return X
        X = np.array(X)
        X[:, [self.m.feat.index(n) for n in drop]] = 0.0
        return X

    def fit(self, arm, tg, alpha, power=1.0, mask=None, drop=()):
        y = arm["y"][tg]
        ok = np.isfinite(y) if mask is None else np.isfinite(y) & mask
        w = arm["w"][ok] ** power
        f = Evaluator.ridge(self.zero(arm["F"][ok], drop), self.free, w, y[ok], arm["total"], alpha)
        return (lambda X: f(self.zero(X, drop))) if drop else f

    def errors(self, fit, tg):
        return fit(self.Ft) - self.tt[tg] - self.yt[tg]

    def rmse(self, fit, tg):
        return float(np.sqrt(np.mean(self.errors(fit, tg) ** 2)))

    def regimes(self):
        ms, te = self.ms, self.test
        w = ms.feat("water")[te]
        q = np.quantile(w, [1 / 3, 2 / 3])
        ya = np.abs(self.yt["water_30"])
        return {"step": ms.step_mask[te], "no_step": ~ms.step_mask[te], "water_low": w < q[0], "water_mid": (w >= q[0]) & (w < q[1]), "water_high": w >= q[1], "transient_top10": ya >= np.quantile(ya, 0.9), "calm": ya < np.quantile(ya, 0.9)}

    def weights_h1(self):
        out = {}
        for k in ("new", "old"):
            out[k] = {}
            for p in self.d["powers"]:
                out[k][str(p)] = {tg: self.rmse(self.fit(self.arms[k], tg, self.d["alpha"], p), tg) for tg in self.hs}
        out["all_unit"] = {tg: self.rmse(self.fit(self.arms["all"], tg, self.d["alpha"], 1.0), tg) for tg in self.hs}
        out["ess_new"] = Evaluator.ess(self.arms["new"]["w"])
        out["w_quantiles_new"] = np.quantile(self.arms["new"]["w"], [0.5, 0.9, 0.99, 0.999, 1.0]).tolist()
        return out

    def regime_h2(self):
        a, d = self.arms["new"], self.d
        post = a["t"] >= d["deploy_t"]
        out = {"rows_pre": int((~post).sum()), "rows_post": int(post.sum()), "ess_post": Evaluator.ess(a["w"][post]), "post_only": {}, "pre_only": {}}
        for p in (1.0, 0.5, 0.0):
            out["post_only"][str(p)] = {tg: self.rmse(self.fit(a, tg, d["alpha"], p, post), tg) for tg in self.hs}
            out["pre_only"][str(p)] = {tg: self.rmse(self.fit(a, tg, d["alpha"], p, ~post), tg) for tg in self.hs}
        allp = self.arms["all"]["t"] >= d["deploy_t"]
        out["all_post_only"] = {tg: self.rmse(self.fit(self.arms["all"], tg, d["alpha"], 1.0, allp), tg) for tg in self.hs}
        out["breakdown"] = {}
        for k in ("old", "new", "all"):
            out["breakdown"][k] = self.breakdown_pair(self.arms[k])
        return out

    def breakdown_pair(self, arm):
        res = {}
        fits = {tg: self.fit(arm, tg, self.d["alpha"]) for tg in self.hs}
        for name, msk in self.regimes().items():
            res[name] = {"rows": int(msk.sum())}
            for tg in self.hs:
                e = self.errors(fits[tg], tg)
                res[name][tg] = float(np.sqrt(np.mean(e[msk] ** 2)))
        return res

    def features_h3(self):
        names, d = self.m.feat, self.d
        out = {"coef": {}, "support": {}, "ablation": {}}
        tg = "water_30"
        fits = {k: self.fit(self.arms[k], tg, d["alpha"]) for k in ("old", "new", "all")}
        for k, f in fits.items():
            out["coef"][k] = dict(zip(names, f.f.w.tolist()))
            out["coef"][k]["_norm"] = float(np.linalg.norm(f.f.w))
        for k in ("old", "new", "all"):
            F = self.arms[k]["F"]
            lo, hi = np.nanquantile(F, d["support_q"], axis=0)
            mn, mx = np.nanmin(F, axis=0), np.nanmax(F, axis=0)
            fo = np.mean((self.Ft < lo) | (self.Ft > hi), axis=0)
            out["support"][k] = {n: {"outside_q": float(fo[j]), "test_min_below": float(np.mean(self.Ft[:, j] < mn[j])), "test_max_above": float(np.mean(self.Ft[:, j] > mx[j]))} for j, n in enumerate(names) if fo[j] > 0.01}
        f = fits["new"]
        Z = f.prep.z(self.Ft, LIN_CLIP, f.free)
        base = float(np.sqrt(np.mean(self.errors(f, tg) ** 2)))
        e0 = f.f.predict(Z) - self.tt[tg] - self.yt[tg]
        zbar = np.average(f.prep.z(self.arms["new"]["F"], LIN_CLIP, f.free), axis=0, weights=self.arms["new"]["w"])
        for j, n in enumerate(names):
            e = e0 - f.f.w[j] * (Z[:, j] - zbar[j])
            out["ablation"][n] = {"rmse_without": float(np.sqrt(np.mean(e ** 2))), "contrib_std": float(np.std(f.f.w[j] * Z[:, j]))}
        out["ablation"]["_base"] = base
        top = sorted(((v["rmse_without"], n) for n, v in out["ablation"].items() if n != "_base"))[: d["top_coef"]]
        out["ablation_best"] = [{"drop": n, "rmse": r} for r, n in top]
        if "step.fx" in self.ms.col:
            sf = self.ms.F[:, self.ms.col["step.fx"]][self.sel.idx].astype(np.float64)
            out["step_fx_max_abs_diff_vs_rebuild"] = float(np.nanmax(np.abs(sf - self.arms["new"]["F"][:, names.index("step.fx")])))
        j = self.ms.yn.index(tg)
        ti = (self.old["t"].to_numpy() - self.ms.k0).astype(np.int64)
        out["target_old_vs_recomputed_max_abs"] = float(np.nanmax(np.abs(self.old["y_" + tg].to_numpy(np.float64) - self.ms.Y[ti, j])))
        return out

    def drops_h3(self):
        d = self.d
        names = self.m.feat
        out = {"variants": {}, "shift": {}}
        for label, drop in d["drops"].items():
            out["variants"][label] = {k: {tg: self.rmse(self.fit(a, tg, d["alpha"], 1.0, None, drop), tg) for tg in self.hs} for k, a in self.arms.items()}
        for n in ("step.fx", "pump_rpm"):
            j = names.index(n)
            q = [0.01, 0.5, 0.99]
            out["shift"][n] = {"test": {"mean": float(np.nanmean(self.Ft[:, j])), "std": float(np.nanstd(self.Ft[:, j])), "q": np.nanquantile(self.Ft[:, j], q).tolist()}}
            for k, a in self.arms.items():
                out["shift"][n][k] = {"mean": float(np.nanmean(a["F"][:, j])), "std": float(np.nanstd(a["F"][:, j])), "q": np.nanquantile(a["F"][:, j], q).tolist()}
        f = self.fit(self.arms["new"], "water_30", d["alpha"])
        j = names.index("step.fx")
        z_shift = (np.nanmean(self.Ft[:, j]) - f.prep.mean[j]) / f.prep.std[j]
        out["fx_bias_w30"] = {"coef_z": float(f.f.w[j]), "test_shift_z": float(z_shift), "implied_bias_k": float(f.f.w[j] * min(max(z_shift, -LIN_CLIP), LIN_CLIP)),
                              "mean_err_with": float(np.mean(self.errors(f, "water_30"))), "mean_err_dropped": float(np.mean(self.errors(self.fit(self.arms["new"], "water_30", d["alpha"], 1.0, None, ["step.fx"]), "water_30")))}
        per = {tg: {"drop_fx": out["variants"]["fx"]["new"][tg], "keep_all": out["variants"]["none"]["new"][tg]} for tg in self.hs}
        mix = {"water_30": per["water_30"]["drop_fx"], "water_120": per["water_120"]["keep_all"]}
        out["per_target_choice_new"] = dict(mix, pass_=bool(mix["water_30"] <= d["pass_w30"] and mix["water_120"] <= d["max_w120"]))
        return out

    def cv(self, arm, tg, alpha, power):
        d = self.d
        y = arm["y"][tg]
        ok = np.isfinite(y)
        t = arm["t"]
        edges = np.quantile(t[ok], np.linspace(0, 1, d["folds"] + 1))
        se, ws = 0.0, 0.0
        for a, b in zip(edges[:-1], edges[1:]):
            va = ok & (t >= a) & (t <= b)
            trn = ok & ((t < a - d["gap_s"]) | (t > b + d["gap_s"]))
            if va.sum() == 0 or trn.sum() == 0:
                continue
            f = Evaluator.ridge(arm["F"][trn], self.free, arm["w"][trn] ** power, y[trn], arm["total"], alpha)
            r = f(arm["F"][va]) - y[va]
            se += float(np.sum(arm["w"][va] * r ** 2))
            ws += float(arm["w"][va].sum())
        return float(np.sqrt(se / ws))

    def alpha_h4(self):
        d = self.d
        out = {}
        for tg in self.hs:
            grid = {}
            for p in d["powers"]:
                for a in d["alphas"]:
                    grid[f"p{p}_a{a:g}"] = {"cv": self.cv(self.arms["new"], tg, a, p), "test": self.rmse(self.fit(self.arms["new"], tg, a, p), tg)}
            by_alpha = min(((p, a) for p in (1.0,) for a in d["alphas"]), key=lambda k: grid[f"p{k[0]}_a{k[1]:g}"]["cv"])
            best = min(((p, a) for p in d["powers"] for a in d["alphas"]), key=lambda k: grid[f"p{k[0]}_a{k[1]:g}"]["cv"])
            out[tg] = {"grid": grid, "cv_alpha_power1": {"alpha": by_alpha[1], "test": grid[f"p1.0_a{by_alpha[1]:g}"]["test"]}, "cv_best": {"power": best[0], "alpha": best[1], "test": grid[f"p{best[0]}_a{best[1]:g}"]["test"]}}
        return out

    def run(self):
        self.load().prepare()
        d = self.d
        base = {k: {tg: self.rmse(self.fit(a, tg, d["alpha"]), tg) for tg in self.hs} for k, a in self.arms.items()}
        out = {"cut_t": int(self.t_cut), "test_rows": int(len(self.test)), "alpha": d["alpha"], "baseline": base, "persistence": {tg: float(np.sqrt(np.mean(self.yt[tg] ** 2))) for tg in self.hs},
               "deployed_json": {tg: float(np.sqrt(np.mean((self.m.parts(self.Ft)[0][h][0] - self.yt[tg]) ** 2))) for tg, h in self.hs.items()}}
        out["H1_weights"] = self.weights_h1()
        out["H2_regime"] = self.regime_h2()
        out["H3_features"] = self.features_h3()
        out["H3_drop"] = self.drops_h3()
        out["H4_alpha"] = self.alpha_h4()
        out["verdict"] = self.verdict(out)
        with open(d["report"], "w") as f:
            json.dump(out, f, indent=1)
        return out

    def verdict(self, o):
        d = self.d
        h1 = [(v["water_30"], v["water_120"]) for v in o["H1_weights"]["new"].values()]
        h2 = [(v["water_30"], v["water_120"]) for k in ("post_only", "pre_only") for v in o["H2_regime"][k].values()]
        h3 = [(o["H3_drop"]["per_target_choice_new"]["water_30"], o["H3_drop"]["per_target_choice_new"]["water_120"])]
        h4 = [(o["H4_alpha"]["water_30"]["cv_best"]["test"], o["H4_alpha"]["water_120"]["cv_best"]["test"]), (o["H4_alpha"]["water_30"]["cv_alpha_power1"]["test"], o["H4_alpha"]["water_120"]["cv_alpha_power1"]["test"])]
        out = {"criterion": f"new-arm water_30 <= {d['pass_w30']} with water_120 <= {d['max_w120']}"}
        for k, v in (("H1_weights", h1), ("H2_regime", h2), ("H3_features", h3), ("H4_alpha", h4)):
            ok = [x for x in v if x[0] <= d["pass_w30"] and x[1] <= d["max_w120"]]
            b = min(v)
            out[k] = {"best_w30": b[0], "w120_at_best": b[1], "explains": bool(ok)}
        out["explained_by"] = [k for k in ("H1_weights", "H2_regime", "H3_features", "H4_alpha") if out[k]["explains"]]
        return out


def main(argv, cfg=CONFIG):
    if argv and argv[0] == "range":
        cfg, argv = FULL, argv[1:]
    if argv and argv[0] == "rangecap":
        cfg, argv = FULL_CAP, argv[1:]
    if argv and argv[0] == "diag":
        Diagnosis(cfg).run()
        return
    if argv and argv[0] == "conformal":
        print(json.dumps(Conformal(cfg).run(), indent=1))
        return
    import psutil
    proc = psutil.Process()
    proc.nice(psutil.BELOW_NORMAL_PRIORITY_CLASS)
    ms = Metaset(cfg).load()
    if argv and argv[0] == "full":
        size = ms.write(ms.assemble(), cfg["full_path"])
        print(json.dumps({"full_rows": ms.T, "full_bytes": size}))
        return
    if argv and argv[0] == "all":
        t0 = time.time()
        ev = Evaluator(ms)
        rep = ev.run()
        ms.write(ms.assemble(), cfg["full_path"])
        con = Conformal(cfg).run()
        cmp = ev.compare()
        with open(cfg["compare"]["report"], "w") as f:
            json.dump(cmp, f, indent=1)
        peak = getattr(proc.memory_info(), "peak_wset", 0)
        rep.update(conformal=con, compare=cmp, peak_ram_gb=peak / 1e9, total_seconds=time.time() - t0)
        with open(cfg["report_path"], "w") as f:
            json.dump(rep, f, indent=1)
        print(json.dumps({"peak_ram_gb": peak / 1e9, "seconds": rep["total_seconds"], "conformal": con["verdict"], "compare": cmp["verdict"]}))
        return
    print(json.dumps(Evaluator(ms).run(), indent=1))


if __name__ == "__main__":
    main(sys.argv[1:])
