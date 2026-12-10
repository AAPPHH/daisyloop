import json
import os
import sys
import time

import numpy as np
import pandas as pd

import metastore
from features import BatchEngine, Spec

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
SCRATCH = os.path.join(os.environ.get("DRIFT_OUT", "."), "drift")

CFG = {
    "spec": os.path.join(ROOT, "models", "feature_spec_deploy.json"),
    "model": os.path.join(ROOT, "models", "model_deploy.json"),
    "golden": os.path.join(ROOT, "models", "golden_deploy.json"),
    "out": SCRATCH,
    "cache": os.path.join(SCRATCH, "cache"),
    "horizons": [30, 60, 90, 120],
    "since": "2020-01-15",
    "periods": {"train_pump_hi": ("2020-01-01", "2020-01-03"), "train_pump_2571": ("2020-01-03", "2020-01-08"), "active_a": ("2020-01-08", "2020-01-15"), "active_b": ("2020-01-15", "2020-01-23")},
    "rls": {"half_life_secs": 21600.0, "update_secs": 10, "min_updates": 180, "bias_max": 1.0, "scale_min": 0.5, "scale_max": 1.5, "hold": [100.0, 300.0, 80.0], "resid_max": 4.0, "jump_k": 0.5, "p0_bias": 0.25, "p0_scale": 0.09, "clamp_p_frac": 0.1, "sat_frac": 0.95, "drift_secs": 21600},
    "live": {30: (0.002, -0.052), 60: (0.006, -0.086), 90: (-0.127, -0.450), 120: (-0.254, -0.486)},
    "criteria": {"scale_tol": 0.15, "scale_live": 0.51, "bias_max": 0.1, "scale_band": (0.8, 1.2), "windows": {"w1": ("2020-01-03", "2020-01-08"), "w2": ("2020-01-08", "2020-01-14"), "w3": ("2020-01-14", "2020-01-17"), "w4": ("2020-01-17", "2020-01-23")}, "gains": (0.7, 1.3), "gain_days": ("2020-01-08", "2020-01-15", "2020-01-16"), "gain_secs": 86400, "track_tol": 0.1, "c3_tol": 0.003, "quiet_tol": 0.15, "cold_starts": ("2020-01-15", "2020-01-17", "2020-01-19", "2020-01-21")},
    "fan_exp": 1.2,
    "est": {"half_life_secs": 21600.0, "mean_secs": 21600.0, "fast_secs": 1800.0, "fv_init": 1.0, "p0_bias": 0.25, "p0_scale": 0.09, "pull": 0.0, "directional": False, "center": False, "gate": None, "tight": None, "sig_p2": None, "q_secs": 86400.0, "q_floor": 0.01, "q_ref": None, "h": 0, "xw": False, "adj": False, "persist": False, "persist_secs": 3600.0, "kappa_eps": 0.01},
    "fixture": {"from": "2020-01-14", "to": "2020-01-17", "updates": 500, "horizons": [60, 120], "path": os.path.join(ROOT, "models", "fixtures", "correction_stream.json")},
    "winner": "opt_a_planner_level",
    "variants": {
        "deployed": {"kind": "deployed"},
        "ridge_const": {"pull": 1, "p0_scale": 0.01},
        "ridge_const_xw": {"pull": 1, "p0_scale": 0.01, "xw": True, "adj": True},
        "ridge_const_xw_persist": {"pull": 1, "p0_scale": 0.01, "xw": True, "adj": True, "persist": True, "kappa_eps": 0.0005},
        "directional": {"directional": True},
        "directional_ridge": {"directional": True, "pull": 1, "p0_scale": 0.03},
        "center_gate": {"center": True, "gate": 0.01},
        "center_gate_ridge": {"center": True, "gate": 0.01, "pull": 1, "p0_scale": 0.01},
        "tight_hold_ridge": {"pull": 1, "p0_scale": 0.03, "tight": 25.0},
        "xw_adj_noridge": {"xw": True, "adj": True},
        "ridge_q": {"pull": 1, "sig_p2": 0.01},
        "ridge_q_xw": {"pull": 1, "sig_p2": 0.01, "xw": True, "adj": True},
        "ridge_q_xw_noadj_persist": {"pull": 1, "sig_p2": 0.01, "xw": True, "persist": True, "kappa_eps": 0.0005},
        "hidden_kappa_in_planner": {"pull": 1, "sig_p2": 0.01, "q_ref": 2.0, "xw": True, "adj": True, "persist": True, "kappa_eps": 0.0005, "planner_hidden": True},
        "opt_a_direct_persist": {"pull": 1, "sig_p2": 0.01, "q_ref": 2.0, "xw": True, "adj": True, "persist": True, "kappa_eps": 0.0005},
        "opt_a_planner_level": {"pull": 1, "sig_p2": 0.01, "q_ref": 2.0, "xw": True, "adj": True, "persist": True, "kappa_eps": 0.0005, "planner_level": True},
        "opt_b_no_persist": {"pull": 1, "sig_p2": 0.01, "q_ref": 2.0, "xw": True, "adj": True},
        "ridge_q_xw_persist": {"pull": 1, "sig_p2": 0.01, "xw": True, "adj": True, "persist": True, "kappa_eps": 0.0005},
    },
    "use_ray": os.environ.get("DRIFT_RAY") == "1",
    "ray_cpus": 2,
    "ray_mem": 8 * 1024 ** 3,
    "pump_levels": [("lt2500", 0, 2500), ("2500_2700", 2500, 2700), ("gt4000", 4000, 6000)],
}


class Model:
    def __init__(self, path):
        m = json.load(open(path))
        self.m = m
        self.names = list(m["targets"])
        r = m["response"]
        self.r = r
        self.feat = m["features"]
        self.free = np.array([n in m.get("free", []) for n in self.feat])

    def dot(self, t, Z, free):
        z = np.where(np.isfinite(Z), (Z - np.array(t["lin"]["mean"])) / np.array(t["lin"]["std"]), 0.0)
        c = np.where(free, z, np.clip(z, -self.m["clip"], self.m["clip"]))
        return t["base"] + c @ np.array(t["lin"]["w"])

    def term(self, F, h):
        r = self.r
        u = np.clip((F[:, self.feat.index(r["pump_feat"])] - r["pump"][0]) / (r["pump"][1] - r["pump"][0]), 0.0, 1.0)
        dead = r["dead"][0] + (r["dead"][1] - r["dead"][0]) * u
        return r["gain"]["water"] * r["k"] * np.maximum(h - dead, 0.0) * F[:, self.feat.index(r["feat"])]

    def parts(self, F):
        out = {}
        W = np.array([t["lin"]["w"] for t in self.m["targets"].values()])
        primary = np.all((W == 0.0)[:, None, :] | np.isfinite(F)[None, :, :], axis=(0, 2))
        fb = self.m["fallback"]
        idx = [self.feat.index(n) if n in self.feat else -1 for n in fb["features"]]
        V = np.stack([F[:, i] if i >= 0 else np.full(len(F), np.nan) for i in idx], 1)
        ffree = self.free[idx]
        for tg, t in self.m["targets"].items():
            h = int(tg.split("_")[1])
            tm = self.term(F, h)
            d = np.where(primary, self.dot(t, F, self.free), self.dot(fb["targets"][tg], V, ffree))
            out[h] = (d - tm, tm, d)
        return out, primary


class Replay:
    def __init__(self, cfg=CFG):
        self.cfg = cfg
        self.spec = Spec.load(cfg["spec"])
        self.model = Model(cfg["model"])

    def features(self):
        raw = self.spec.raw_channels()
        scfg = dict(metastore.CONFIG)
        scfg["cache_dir"] = self.cfg["cache"]
        meta, X = metastore.HistoryStore(scfg).load(raw)
        ix = {c["channel"]: i for i, c in enumerate(meta["channels"])}
        v = BatchEngine(self.spec).run(X, ix, meta["k0"])
        F = np.stack([v[n] for n in self.model.feat], 1)
        extra = {n: v[n] for n in ("water", "fan_rpm", "pump_rpm", "pump_pow", "cpu_pkg_w", "gpu_w", "water_minus_amb", "ph.q", "water.e5.d30", "water.e5.d120", "ph.q.e120", "ph.q.e600") if n in v}
        return meta["k0"], F, extra

    def run(self):
        k0, F, ex = self.features()
        parts, primary = self.model.parts(F)
        out = {"k0": np.array([k0]), "primary": primary}
        for h, (v, t, d) in parts.items():
            out[f"v{h}"], out[f"t{h}"], out[f"d{h}"] = v, t, d
        out["fx"] = F[:, self.model.feat.index("step.fx")]
        out.update({f"x_{k}": a for k, a in ex.items()})
        return out

    def golden(self, out):
        g = json.load(open(self.cfg["golden"]))
        i0 = g["k0"] - int(out["k0"][0])
        rows = []
        for t, p in zip(g["ticks"], g["expected_predictions"]):
            for tg, val in p.items():
                if val is not None:
                    rows.append((t, int(tg.split("_")[1]), abs(out[f"v{tg.split('_')[1]}"][i0 + t] - val), abs(out[f"t{tg.split('_')[1]}"][i0 + t])))
        a = np.array(rows)
        e = np.where(np.isfinite(a[:, 2]), a[:, 2], 1e9)
        res = {"n": len(a), "p50": float(np.median(e)), "p95": float(np.percentile(e, 95)), "max": float(e.max())}
        for lo in (0, 1800, 3600):
            m = a[:, 0] >= lo
            res[f"max_after_{lo}"] = float(e[m].max()) if m.any() else None
        return res


class Rls:
    def __init__(self, c):
        self.c = c
        self.theta = np.zeros(2)
        self.p = np.array([[c["p0_bias"], 0.0], [0.0, c["p0_scale"]]])
        self.n = 0
        self.sat = 0
        self.lam = 0.5 ** (c["update_secs"] / c["half_life_secs"])

    def update(self, resid, response, epoch):
        c, lam = self.c, self.lam
        phi = np.array([1.0, response])
        pp = self.p @ phi
        den = lam + phi @ pp
        k = pp / den
        self.theta = self.theta + k * (resid - self.theta @ phi)
        self.p = (self.p - np.outer(k, pp)) / lam
        off = 0.5 * (self.p[0, 1] + self.p[1, 0])
        self.p[0, 1] = self.p[1, 0] = off
        s0, s1 = min(c["p0_bias"] / self.p[0, 0], 1.0), min(c["p0_scale"] / self.p[1, 1], 1.0)
        self.p[0, 0] *= s0
        self.p[1, 1] *= s1
        self.p[0, 1] *= (s0 * s1) ** 0.5
        self.p[1, 0] = self.p[0, 1]
        lo, hi = [-c["bias_max"], c["scale_min"] - 1.0], [c["bias_max"], c["scale_max"] - 1.0]
        cl = np.clip(self.theta, lo, hi)
        if (cl != self.theta).any():
            self.theta = cl
            mid = [c["p0_bias"] * c["clamp_p_frac"], c["p0_scale"] * c["clamp_p_frac"]]
            for i in range(2):
                self.p[i, i] = 0.5 * (self.p[i, i] + mid[i])
            self.p[0, 1] *= 0.5
            self.p[1, 0] = self.p[0, 1]
        sat = abs(self.theta[0]) >= c["sat_frac"] * c["bias_max"] or self.theta[1] <= c["sat_frac"] * (c["scale_min"] - 1.0) or self.theta[1] >= c["sat_frac"] * (c["scale_max"] - 1.0)
        self.sat = (self.sat or epoch) if sat else 0
        self.n += 1


class Selector:
    def __init__(self, out, cfg=CFG):
        self.cfg = cfg
        self.o = out
        self.k0 = int(out["k0"][0])
        self.T = len(out["x_water"])
        w = out["x_water"]
        dw = np.abs(np.diff(w, prepend=np.nan))
        ctl = [out["x_fan_rpm"], out["x_pump_rpm"], np.nan_to_num(out["x_cpu_pkg_w"], nan=np.nan) + out["x_gpu_w"] + out["x_pump_pow"]]
        self.ctl = ctl
        self.bad = (~np.isfinite(w) | (dw > cfg["rls"]["jump_k"]) | ~np.isfinite(ctl[0]) | ~np.isfinite(ctl[1])).astype(float)
        ch = np.nan_to_num(dw, nan=0.0) > 0
        idx = np.where(ch, np.arange(self.T), -1)
        self.changed = np.maximum.accumulate(idx)

    def roll(self, a, h, f):
        return getattr(pd.Series(a).rolling(h + 1), f)().to_numpy()

    def horizon(self, h):
        o, c = self.o, self.cfg["rls"]
        w = o["x_water"]
        real = np.full(self.T, np.nan)
        real[:-h] = w[h:] - w[:-h]
        v, t = o[f"v{h}"], o[f"t{h}"]
        resp = -t
        resid = real - v
        ok = self.roll(self.bad, h, "sum") == 0
        held = np.ones(self.T, bool)
        for k in range(3):
            a = self.ctl[k]
            held &= (self.roll(a, h, "max") - self.roll(a, h, "min")) <= c["hold"][k]
        held = np.roll(held, -h)
        ok = np.roll(ok, -h)
        chg = np.roll(self.changed, -h) > np.arange(self.T)
        pred = np.isfinite(v) & np.isfinite(resp)
        elig = ok & held & chg & pred & np.isfinite(resid) & (np.abs(resid) <= c["resid_max"])
        elig[self.T - h:] = False
        return {"elig": elig, "resid": resid, "resp": resp, "real": real, "open": ok & pred & np.isfinite(resid) & (np.arange(self.T) < self.T - h)}

    def origin_epoch(self):
        return self.k0 + np.arange(self.T)


class Offline:
    def __init__(self, out, cfg=CFG):
        self.cfg = cfg
        self.o = out
        self.sel = Selector(out, cfg)
        self.h = {h: self.sel.horizon(h) for h in cfg["horizons"]}
        self.ep = self.sel.origin_epoch()

    def day(self, s):
        return int(pd.Timestamp(s, tz="UTC").timestamp())

    def span(self, a, b):
        m = (self.ep >= self.day(a)) & (self.ep < self.day(b))
        return m

    @staticmethod
    def ls(resid, resp, extra=None):
        if len(resid) < 50:
            return {"n": int(len(resid))}
        A = np.column_stack([np.ones(len(resid)), resp] + ([] if extra is None else [extra]))
        co, *_ = np.linalg.lstsq(A, resid, rcond=None)
        e = resid - A @ co
        cov = np.linalg.pinv(A.T @ A) * e.var()
        return {"n": int(len(resid)), "bias": round(float(co[0]), 3), "scale": round(float(1 + co[1]), 3), "se_scale": round(float(np.sqrt(cov[1, 1])), 3), "resp_sd": round(float(resp.std()), 3), "resp_mean": round(float(resp.mean()), 3), "resid_sd": round(float(resid.std()), 3)}

    def rls(self, h):
        r = Rls(self.cfg["rls"])
        d = self.h[h]
        idx = np.where(d["elig"])[0]
        next_at, trace = 0, []
        for i in idx:
            e = self.ep[i] + h
            if e < next_at:
                continue
            r.update(d["resid"][i], d["resp"][i], e)
            next_at = e + self.cfg["rls"]["update_secs"]
            if r.n % 360 == 0:
                trace.append((int(e), float(r.theta[0]), float(1 + r.theta[1])))
        return r, trace

    def rls_at(self, h, ends):
        r = Rls(self.cfg["rls"])
        d = self.h[h]
        idx = np.where(d["elig"])[0]
        res, next_at, j = {}, 0, 0
        for i in idx:
            e = self.ep[i] + h
            while j < len(ends) and e >= ends[j]:
                res[ends[j]] = (round(float(r.theta[0]), 3), round(float(1 + r.theta[1]), 3))
                j += 1
            if e < next_at:
                continue
            r.update(d["resid"][i], d["resp"][i], e)
            next_at = e + self.cfg["rls"]["update_secs"]
        for e in ends[j:]:
            res[e] = (round(float(r.theta[0]), 3), round(float(1 + r.theta[1]), 3))
        return res


class Hypotheses:
    def __init__(self, off, cfg=CFG):
        self.off, self.cfg, self.o = off, cfg, off.o

    def mask(self, h, a, b, extra=None):
        m = self.off.h[h]["elig"] & self.off.span(a, b)
        return m if extra is None else m & extra

    def fit(self, h, m, extra=None):
        d = self.off.h[h]
        ex = None if extra is None else np.column_stack([e[m] for e in extra])
        return Offline.ls(d["resid"][m], d["resp"][m], ex)

    def reproduce(self):
        res = {"live": {h: {"bias": b, "scale": 1 + s} for h, (b, s) in self.cfg["live"].items()}, "rls_end": {}, "ls_recent": {}}
        for h in self.cfg["horizons"]:
            r, _ = self.off.rls(h)
            res["rls_end"][h] = {"bias": round(float(r.theta[0]), 3), "scale": round(float(1 + r.theta[1]), 3), "n": r.n, "sat_since": int(r.sat)}
            res["ls_recent"][h] = self.fit(h, self.mask(h, "2020-01-21", "2020-01-23"))
        res["rls_daily"] = {h: self.off.rls_at(h, [self.off.day(f"2020-01-{d:02d}") for d in range(8, 23)]) for h in (90, 120)}
        return res

    def periods(self):
        return {h: {p: self.fit(h, self.mask(h, *ab)) for p, ab in self.cfg["periods"].items()} for h in self.cfg["horizons"]}

    def daily(self):
        out = {}
        for d in range(1, 23):
            a, b = f"2020-01-{d:02d}", f"2020-01-{d + 1:02d}" if d < 30 else "2020-01-31"
            out[a] = {h: self.fit(h, self.mask(h, a, b)) for h in (60, 120)}
        return out

    def pump_levels(self):
        pr = self.o["x_pump_rpm"]
        res = {}
        for name, lo, hi in self.cfg["pump_levels"]:
            pm = (pr >= lo) & (pr < hi)
            res[name] = {h: {p: self.fit(h, self.mask(h, *ab, pm)) for p, ab in self.cfg["periods"].items()} for h in (60, 90, 120)}
        return res

    def pump_fine(self):
        pr = self.o["x_pump_rpm"]
        res = {}
        for lo, hi in [(2400, 2450), (2450, 2500), (2540, 2600), (4780, 4840)]:
            pm = (pr >= lo) & (pr < hi)
            res[f"{lo}-{hi}"] = {h: self.fit(h, self.mask(h, "2020-01-01", "2020-01-23", pm)) for h in (60, 120)}
        return res

    def confounding(self):
        o, res = self.o, {}
        covs = {"heat": o["x_ph.q.e120"], "water_minus_amb": o["x_water_minus_amb"], "slope30": o["x_water.e5.d30"], "slope120": o["x_water.e5.d120"], "heat600": o["x_ph.q.e600"]}
        for name, (a, b) in (("train", ("2020-01-03", "2020-01-08")), ("excited", ("2020-01-14", "2020-01-17")), ("quiet", ("2020-01-17", "2020-01-23"))):
            fan, heat = o["x_fan_rpm"], o["x_ph.q.e120"]
            m = np.isfinite(fan) & np.isfinite(heat) & self.off.span(a, b)
            r = {"corr_fan_heat": round(float(np.corrcoef(fan[m], heat[m])[0, 1]), 3), "corr_resp_heat": round(float(np.corrcoef(-o["t120"][m & np.isfinite(o["t120"])], heat[m & np.isfinite(o["t120"])])[0, 1]), 3)}
            for h in (90, 120):
                mm = self.mask(h, a, b)
                for k in covs:
                    mm &= np.isfinite(covs[k])
                r[f"corr_resp{h}"] = {k: round(float(np.corrcoef(self.off.h[h]["resp"][mm], v[mm])[0, 1]), 3) for k, v in covs.items()}
                r[h] = {"base": self.fit(h, mm), "plus_all_covs": self.fit(h, mm, list(covs.values())), **{f"plus_{k}": self.fit(h, mm, [v]) for k, v in covs.items()}}
            res[name] = r
        return res

    def dynamics(self):
        fan, res = self.o["x_fan_rpm"], {}
        for name, ab in {"train": ("2020-01-03", "2020-01-08"), "active_a": ("2020-01-08", "2020-01-15"), "active_b": ("2020-01-15", "2020-01-23")}.items():
            m = self.off.span(*ab) & np.isfinite(fan)
            d120 = np.abs(np.roll(fan, -120) - fan)[m]
            d10 = np.abs(np.roll(fan, -10) - fan)[m]
            sel = self.off.h[120]["elig"] & m
            res[name] = {"fan_sd": round(float(fan[m].std()), 1), "fan_med": round(float(np.median(fan[m])), 1), "abs_dfan120_mean": round(float(np.nanmean(d120)), 1), "abs_dfan10_mean": round(float(np.nanmean(d10)), 2), "elig_frac_120": round(float(sel.sum() / max(m.sum(), 1)), 3), "resp120_sd": round(float((-self.o["t120"][sel]).std()), 3) if sel.sum() > 10 else None}
        bins = {}
        for h in (120,):
            d = self.off.h[h]
            rng = pd.Series(fan).rolling(h + 1).max().to_numpy() - pd.Series(fan).rolling(h + 1).min().to_numpy()
            rng = np.roll(rng, -h)
            allm = np.isfinite(d["resid"]) & np.isfinite(d["resp"]) & (np.abs(d["resid"]) <= 4) & self.off.span(self.cfg["since"], "2020-01-23") & np.isfinite(rng)
            for lo, hi in [(0, 25), (25, 100), (100, 250), (250, 5000)]:
                bins[f"fanrange_{lo}_{hi}"] = self.fit(h, allm & (rng >= lo) & (rng < hi))
        res["scale_by_fan_range_recent_unheld"] = bins
        return res

    def fan_levels(self):
        fan, res = self.o["x_fan_rpm"], {}
        for lo, hi in [(0, 450), (450, 550), (550, 700), (700, 1000), (1000, 1500)]:
            fm = (fan >= lo) & (fan < hi)
            res[f"fan_{lo}_{hi}"] = {h: self.fit(h, self.mask(h, self.cfg["since"], "2020-01-23", fm)) for h in (60, 120)}
        return res

    def shape(self):
        res = {}
        for name, (a, b) in (("train", ("2020-01-03", "2020-01-08")), ("recent", (self.cfg["since"], "2020-01-23"))):
            r = {}
            for h in self.cfg["horizons"]:
                m = self.mask(h, a, b) & np.isfinite(self.o["fx"])
                d = self.off.h[h]
                fx = self.o["fx"][m]
                if m.sum() < 50:
                    continue
                A = np.column_stack([np.ones(m.sum()), fx])
                co, *_ = np.linalg.lstsq(A, d["resid"][m] + d["resp"][m] * 0 + (-self.o[f"t{h}"][m]) * 0, rcond=None)
                kmod = float(np.mean(self.o[f"t{h}"][m] / np.where(fx != 0, fx, np.nan)))
                r[h] = {"resid_per_fx": round(float(co[1]), 5), "model_term_per_fx": round(kmod, 5), "fx_mean": round(float(fx.mean()), 3)}
            res[name] = r
        return res


class Identifiability:
    def __init__(self, off, cfg=CFG):
        self.off, self.cfg = off, cfg

    def boot(self, h, a, b, block=1200, reps=200, seed=0):
        d = self.off.h[h]
        m = self.off.h[h]["elig"] & self.off.span(a, b)
        i = np.where(m)[0]
        if len(i) < 100:
            return {"n": int(len(i))}
        blk = (self.off.ep[i] // block).astype(np.int64)
        ub, inv = np.unique(blk, return_inverse=True)
        rng = np.random.default_rng(seed)
        r, x = d["resid"][i], d["resp"][i]
        sums = [np.array([[1.0, x[inv == k].sum()], [x[inv == k].sum(), (x[inv == k] ** 2).sum()]]) for k in range(len(ub))]
        rhs = [np.array([r[inv == k].sum(), (r[inv == k] * x[inv == k]).sum()]) for k in range(len(ub))]
        for k in range(len(ub)):
            sums[k][0, 0] = float((inv == k).sum())
        out = []
        for _ in range(reps):
            pick = rng.integers(0, len(ub), len(ub))
            A, y = sum(sums[k] for k in pick), sum(rhs[k] for k in pick)
            out.append(1 + np.linalg.solve(A + 1e-12 * np.eye(2), y)[1])
        q = np.percentile(out, [5, 50, 95])
        return {"n": int(len(i)), "blocks": int(len(ub)), "scale_p5": round(float(q[0]), 3), "scale_p50": round(float(q[1]), 3), "scale_p95": round(float(q[2]), 3)}

    def placebo(self, h, a, b, shifts=(3 * 3600, 6 * 3600, 12 * 3600)):
        d = self.off.h[h]
        m = d["elig"] & self.off.span(a, b)
        res = {"real": Offline.ls(d["resid"][m], d["resp"][m])}
        for sh in shifts:
            x = np.roll(d["resp"], sh)
            mm = m & np.isfinite(x)
            res[f"shift_{sh}"] = Offline.ls(d["resid"][mm], x[mm])
        return res

    def mean_resid(self, a, b):
        res = {}
        for h in self.cfg["horizons"]:
            d = self.off.h[h]
            m = d["elig"] & self.off.span(a, b)
            res[h] = {"mean_resid": round(float(d["resid"][m].mean()), 3), "mean_resp": round(float(d["resp"][m].mean()), 3), "resp_sd": round(float(d["resp"][m].std()), 3), "rmse_raw": round(float(np.sqrt((d["resid"][m] ** 2).mean())), 3)}
        return res

    def global_fit(self):
        return {h: {"all": Offline.ls(self.off.h[h]["resid"][self.off.h[h]["elig"] & self.off.span("2020-01-03", "2020-01-23")], self.off.h[h]["resp"][self.off.h[h]["elig"] & self.off.span("2020-01-03", "2020-01-23")])} for h in self.cfg["horizons"]}


class Series:
    def __init__(self, off, h, cfg=CFG):
        o, d = off.o, off.h[h]
        fan = o["x_fan_rpm"]
        p = np.maximum(fan, 0.0) ** cfg["fan_exp"]
        ratio = np.roll(pd.Series(p).rolling(h + 1).mean().to_numpy(), -h) / np.where(fan > 50.0, p, np.nan)
        ratio = np.clip(np.nan_to_num(ratio, nan=1.0), 0.5, 2.0)
        s = pd.Series(fan)
        rng = np.roll(s.rolling(h + 1).max().to_numpy() - s.rolling(h + 1).min().to_numpy(), -h)
        i = np.where(d["elig"])[0]
        self.h, self.ep, self.off = h, off.ep[i], off
        self.resid, self.x0 = d["resid"][i], d["resp"][i]
        u = np.where(d["open"])[0]
        self.u_ep, self.u_resid, self.u_x0 = off.ep[u], d["resid"][u], d["resp"][u]
        self.xw = self.x0 * ratio[i]
        self.rng = rng[i]
        step = cfg["rls"]["update_secs"]
        keep, nxt = [], 0
        for k, e in enumerate(self.ep + h):
            if e >= nxt:
                keep.append(k)
                nxt = e + step
        self.sched = np.array(keep)
        self.noise = None

    def span(self, a, b):
        return (self.ep >= self.off.day(a)) & (self.ep < self.off.day(b))

    def fit_noise(self, a, b):
        m = self.span(a, b)
        y = self.resid[m] - (self.xw[m] - self.x0[m])
        A = np.column_stack([np.ones(m.sum()), self.xw[m]])
        co, *_ = np.linalg.lstsq(A, y, rcond=None)
        self.noise = np.zeros(len(self.ep))
        self.noise[m] = y - A @ co
        return self

    def synthetic(self, gain, day):
        g = np.where(self.ep >= self.off.day(day), gain, 1.0)
        return self.noise + (self.xw - self.x0) + (g - 1.0) * self.xw


class Base:
    def __init__(self, c):
        self.r = Rls(c["rls"])

    def update(self, y, x, rng, e, x0=0.0):
        self.r.update(y, x, e)
        return self.r.theta[0], self.r.theta[1], self.r.n, self.r.sat, 0.0, 1.0


class Est:
    def __init__(self, c):
        self.c = c
        step = c["rls"]["update_secs"]
        self.lam = 0.5 ** (step / c["half_life_secs"])
        self.am = 0.5 ** (step / c["mean_secs"])
        self.af = 0.5 ** (step / c["fast_secs"])
        self.R0 = [1.0 / c["p0_bias"], 0.0, 1.0 / c["p0_scale"]]
        self.R = list(self.R0)
        self.th = [0.0, 0.0]
        self.m = None
        self.fm = None
        self.fv = c["fv_init"]
        self.n = 0
        self.sat = 0
        self.fired = 0
        self.ap = 0.5 ** (step / c["persist_secs"])
        self.st = None
        self.aq = 0.5 ** (step / c["q_secs"])
        self.q = None

    def persistence(self, x0, xw):
        c = self.c
        if self.st is None:
            self.st = [x0, xw, 0.0, 0.0]
        a, st = self.ap, self.st
        d0, d1 = x0 - st[0], xw - st[1]
        st[0] += (1 - a) * d0
        st[1] += (1 - a) * d1
        st[2] = a * (st[2] + (1 - a) * d0 * d0)
        st[3] = a * (st[3] + (1 - a) * d0 * d1)
        k = (st[3] + c["kappa_eps"]) / (st[2] + c["kappa_eps"])
        k = min(max(k, 0.0), 1.0)
        return st[1] - k * st[0], k

    @staticmethod
    def solve(R, bv):
        det = R[0] * R[2] - R[1] * R[1]
        return [(R[2] * bv[0] - R[1] * bv[1]) / det, (R[0] * bv[1] - R[1] * bv[0]) / det]

    def update(self, y, x, rng, e, x0=0.0):
        c, R, th = self.c, self.R, self.th
        if self.q is None:
            self.q = max(x * x, c["q_floor"])
            if c["q_ref"]:
                self.q = c["q_ref"] * (c["h"] / 120.0) ** 3
            if c["sig_p2"]:
                R[2] = self.R0[2] = self.q / c["sig_p2"]
        if self.m is None:
            self.m, self.fm = (x if c["center"] else 0.0), x
        if c["center"]:
            m = self.am * self.m + (1 - self.am) * x
            dl = m - self.m
            self.m = m
            th[0] += dl * th[1]
            R[0], R[1] = R[0] + 2 * dl * R[1] + dl * dl * R[2], R[1] + dl * R[2]
        xc = x - self.m
        dev = x - self.fm
        self.fm += (1 - self.af) * dev
        self.fv = self.af * (self.fv + (1 - self.af) * dev * dev)
        bv = [R[0] * th[0] + R[1] * th[1], R[1] * th[0] + R[2] * th[1]]
        lam, pull = self.lam, c["pull"]
        if c["directional"]:
            u = [R[0] + R[1] * xc, R[1] + R[2] * xc]
            q = u[0] + u[1] * xc
            f = (1 - lam) / q if q > 1e-12 else 0.0
            Rd = [R[0] - f * u[0] * u[0], R[1] - f * u[0] * u[1], R[2] - f * u[1] * u[1]]
            ut = f * (u[0] * th[0] + u[1] * th[1])
            bv = [bv[0] - ut * u[0], bv[1] - ut * u[1]]
        else:
            Rd = [lam * v for v in R]
            bv = [lam * v for v in bv]
        self.q += (1 - self.aq) * (x * x - self.q)
        if c["q_ref"]:
            self.q = c["q_ref"] * (c["h"] / 120.0) ** 3
        r0s = self.q / c["sig_p2"] if c["sig_p2"] else self.R0[2]
        Rd[0] += (1 - lam) * pull * self.R0[0]
        Rd[2] += (1 - lam) * pull * r0s
        quiet = (c["gate"] is not None and self.fv < c["gate"]) or (c["tight"] is not None and rng > c["tight"])
        Rd[0] += 1.0
        if quiet:
            bv[0] += y - th[1] * xc
        else:
            Rd[1] += xc
            Rd[2] += xc * xc
            bv[0] += y
            bv[1] += y * xc
        self.fired += quiet
        self.R = Rd
        th = self.solve(Rd, bv)
        braw = th[0] - th[1] * self.m
        sc = c["rls"]
        sm = (sc["scale_min"] - 1.0, sc["scale_max"] - 1.0)
        cb, cs = min(max(braw, -sc["bias_max"]), sc["bias_max"]), min(max(th[1], sm[0]), sm[1])
        if (cb, cs) != (braw, th[1]) and not c["center"]:
            if cb != braw:
                cs = min(max((bv[1] - Rd[1] * cb) / Rd[2], sm[0]), sm[1])
            else:
                cb = min(max((bv[0] - Rd[1] * cs) / Rd[0], -sc["bias_max"]), sc["bias_max"])
            th = [cb, cs]
            braw = cb
        elif (cb, cs) != (braw, th[1]):
            th = [cb + cs * self.m, cs]
            braw = cb
        self.th = th
        self.n += 1
        sat = abs(braw) >= sc["sat_frac"] * sc["bias_max"] or th[1] <= sc["sat_frac"] * sm[0] or th[1] >= sc["sat_frac"] * sm[1]
        self.sat = (self.sat or e) if sat else 0
        al, ka = self.persistence(x0, x) if c["persist"] else (0.0, 1.0)
        return braw, th[1], self.n, self.sat, al, ka


class Gate:
    def __init__(self, scorer, cfg=CFG):
        self.sc, self.cfg = scorer, cfg

    def measures(self, s):
        c = self.cfg["est"]
        k = s.sched
        x = s.x0[k]
        am, af = 0.5 ** (10 / 86400.0), 0.5 ** (10 / c["fast_secs"])
        old, new = np.empty(len(x)), np.empty(len(x))
        mean, var, fm, fv = x[0], 0.0, x[0], c["fv_init"]
        for j, v in enumerate(x):
            mean = am * mean + (1 - am) * v
            var = af * var + (1 - af) * (v - mean) ** 2
            d = v - fm
            fm += (1 - af) * d
            fv = af * (fv + (1 - af) * d * d)
            old[j], new[j] = var, fv
        return s.ep[k], old, new

    def report(self, thr=0.0025):
        res = {}
        for h in (90, 120):
            ep, old, new = self.measures(self.sc.series[h])
            row = {"threshold_var": thr, "old_gate_fire_frac": round(float((old < thr).mean()), 4), "new_gate_fire_frac": round(float((new < thr).mean()), 4)}
            for name, (a, b) in self.cfg["criteria"]["windows"].items():
                m = (ep >= self.sc.off.day(a)) & (ep < self.sc.off.day(b))
                row[name] = {"old": round(float((old[m] < thr).mean()), 3) if m.any() else None, "new": round(float((new[m] < thr).mean()), 3) if m.any() else None}
            res[h] = row
        return res


class Scorer:
    def __init__(self, off, cfg=CFG):
        self.off, self.cfg = off, cfg
        self.series = {h: Series(off, h, cfg).fit_noise("2020-01-03", "2020-01-23") for h in cfg["horizons"]}
        self.ends = [off.day(f"2020-01-{d:02d}") for d in range(15, 24)]
        self.t0 = off.day("2020-01-03")
        self.cache = {}

    def stream(self, s, vc, y, start=None):
        c = self.cfg
        est = Base(c) if vc.get("kind") == "deployed" else Est({**c["est"], **vc, "rls": c["rls"], "h": s.h})
        xs = s.xw if vc.get("xw") else s.x0
        yy = y - (s.xw - s.x0) if vc.get("adj") else y
        k = s.sched[s.ep[s.sched] >= (self.t0 if start is None else self.off.day(start)) - s.h]
        out = np.empty((len(k), 7))
        for j, i in enumerate(k):
            out[j] = (s.ep[i] + s.h, *est.update(yy[i], xs[i], s.rng[i], s.ep[i] + s.h, s.x0[i]))
        return out, getattr(est, "fired", 0) / max(len(k), 1)

    @staticmethod
    def at(out, t):
        j = np.searchsorted(out[:, 0], t, side="right") - 1
        return (float(out[j, 1]), 1.0 + float(out[j, 2])) if j >= 0 else (0.0, 1.0)

    def rmse(self, s, out, a, b, persist=False, unfiltered=False, planner=False):
        ep, resid, x0 = (s.u_ep, s.u_resid, s.u_x0) if unfiltered else (s.ep, s.resid, s.x0)
        m = (ep >= self.off.day(a)) & (ep < self.off.day(b))
        j = np.searchsorted(out[:, 0], ep[m], side="right") - 1
        jj = np.maximum(j, 0)
        ok = (j >= 0) & (out[jj, 3] >= self.cfg["rls"]["min_updates"])
        xh = out[jj, 5] + out[jj, 6] * x0[m]
        direct = out[jj, 1] + out[jj, 2] * xh + (xh - x0[m] if persist else 0.0)
        plain = out[jj, 1] + out[jj, 2] * x0[m]
        delta = np.where(ok, plain + (direct - plain) if planner else direct, 0.0)
        return float(np.sqrt(np.mean(resid[m] ** 2))), float(np.sqrt(np.mean((resid[m] - delta) ** 2)))

    def sensitivity(self, out, vc):
        ok = (out[:, 3] >= self.cfg["rls"]["min_updates"]) & (out[:, 0] >= self.off.day("2020-01-17")) & (out[:, 0] < self.off.day("2020-01-23"))
        s1, ka = 1.0 + out[ok, 2], out[ok, 6]
        hid = s1 * ka
        return {"reported_1_plus_s_median": round(float(np.median(s1)), 3), "hidden_kappa_median": round(float(np.median(ka)), 3), "planner_median": round(float(np.median(hid)) if vc.get("planner_hidden") else float(np.median(s1)), 3), "planner_min": round(float(hid.min()) if vc.get("planner_hidden") else float(s1.min()), 3), "planner_over_reported_median": round(float(np.median(hid / s1)) if vc.get("planner_hidden") else 1.0, 3)}

    def drift_flag(self, out):
        sat = out[:, 4]
        return bool(np.any((sat != 0) & (out[:, 0] - sat > self.cfg["rls"]["drift_secs"])))

    def quiet_dev(self, out):
        return max(abs(self.at(out, t)[1] - 1.0) for t in range(self.off.day("2020-01-17"), self.off.day("2020-01-23"), 600))

    def cold(self, vc):
        cr = self.cfg["criteria"]
        worst, fired = 0.0, False
        for st in cr["cold_starts"]:
            for s in self.series.values():
                o, _ = self.stream(s, vc, s.resid, start=st)
                t0 = self.off.day(st) + 3600
                worst = max(worst, max(abs(self.at(o, t)[1] - 1.0) for t in range(t0, self.t0 + 20 * 86400, 3600)))
                fired |= self.drift_flag(o)
        return {"worst_scale_dev": round(worst, 3), "fired": fired}

    def score(self, vc):
        cr = self.cfg["criteria"]
        res = {"C1": {}, "C2": {}, "C3": {}, "C3u": {}, "sens": {}}
        c4 = {}
        for h, s in self.series.items():
            out, fire = self.stream(s, vc, s.resid)
            pts = [self.at(out, t) for t in self.ends]
            res["C1"][h] = {"worst_scale_dev": round(max(abs(p[1] - 1.0) for p in pts), 3), "worst_bias": round(max(abs(p[0]) for p in pts), 3), "end": [round(pts[-1][0], 3), round(pts[-1][1], 3)], "ok": all(cr["scale_band"][0] <= p[1] <= cr["scale_band"][1] and abs(p[0]) <= cr["bias_max"] for p in pts)}
            res["C2"][h] = {"fired": self.drift_flag(out), "quiet_row_frac": round(fire, 3)}
            res["C3"][h] = {name: [round(v, 4) for v in self.rmse(s, out, a, b, vc.get('persist', False), False, vc.get('planner_level', False))] for name, (a, b) in cr["windows"].items()}
            res["C3u"][h] = {name: [round(v, 4) for v in self.rmse(s, out, a, b, vc.get('persist', False), True, vc.get('planner_level', False))] for name, (a, b) in cr["windows"].items()}
            res["sens"][h] = self.sensitivity(out, vc)
            c4[f"{h}_quiet_real_dev"] = round(self.quiet_dev(out), 3)
            o2, _ = self.stream(s, vc, s.synthetic(1.0, "2020-01-30"))
            c4[f"{h}_quiet_syn_dev"] = round(self.quiet_dev(o2), 3)
            for gain in cr["gains"]:
                for day in cr["gain_days"]:
                    o3, _ = self.stream(s, vc, s.synthetic(gain, day))
                    c4[f"{h}_g{gain}_{day[-2:]}"] = round(abs(self.at(o3, self.off.day(day) + cr["gain_secs"])[1] - gain), 3)
        res["C1cold"] = self.cold(vc)
        res["C4"] = {"worst_track_err_24h": max(v for k, v in c4.items() if "_g" in k), "worst_quiet_dev": max(v for k, v in c4.items() if "quiet_syn" in k), "detail": c4}
        return res

    def table(self, variants):
        cr = self.cfg["criteria"]
        rows, ref = {}, None
        for name, vc in variants.items():
            res = self.score(vc)
            ref = res if name == "deployed" else ref
            raw = max(cor - raw_ for r in res["C3"].values() for raw_, cor in r.values())
            dep = max(cor - ref["C3"][h][w][1] for h, r in res["C3"].items() for w, (_, cor) in r.items())
            rawu = max(cor - raw_ for r in res["C3u"].values() for raw_, cor in r.values())
            depu = max(cor - ref["C3u"][h][w][1] for h, r in res["C3u"].items() for w, (_, cor) in r.items())
            res["C3_summary"] = {"max_corr_minus_raw": round(raw, 4), "max_corr_minus_deployed": round(dep, 4), "unfiltered_max_corr_minus_raw": round(rawu, 4), "unfiltered_max_corr_minus_deployed": round(depu, 4)}
            res["ok"] = {"C1": all(v["ok"] for v in res["C1"].values()), "C2": not any(v["fired"] for v in res["C2"].values()), "C3": bool(raw <= 1e-4 and dep <= cr["c3_tol"] and depu <= cr["c3_tol"]), "C4": bool(res["C4"]["worst_track_err_24h"] <= cr["track_tol"] and res["C4"]["worst_quiet_dev"] <= cr["quiet_tol"]), "C1cold": bool(res["C1cold"]["worst_scale_dev"] <= cr["scale_band"][1] - 1.0 and not res["C1cold"]["fired"])}
            res["pass_all"] = all(res["ok"].values())
            rows[name] = res
        return rows


class Decomp:
    def __init__(self, off, cfg=CFG):
        self.off, self.cfg, self.o = off, cfg, off.o
        self.ta = 23.34
        self.spans = {"train_2571": ("2020-01-03", "2020-01-08"), "active_a": ("2020-01-08", "2020-01-14"), "excited": ("2020-01-14", "2020-01-17"), "quiet": ("2020-01-17", "2020-01-23")}

    def parts(self, h, m, wref=34.0, ta=None):
        d, w = self.off.h[h], self.o["x_water"]
        ta = self.ta if ta is None else ta
        base = d["resp"][m] / (w[m] - self.ta)
        xf = base * (wref - ta)
        xw = base * (w[m] - wref)
        return xf, xw

    def split(self):
        res = {}
        for h in (90, 120):
            res[h] = {}
            for name, (a, b) in self.spans.items():
                m = self.off.h[h]["elig"] & self.off.span(a, b) & (np.abs(self.o["x_water"] - self.ta) > 1.0)
                if m.sum() < 200:
                    continue
                xf, xw = self.parts(h, m)
                y = self.off.h[h]["resid"][m]
                A = np.column_stack([np.ones(m.sum()), xf, xw])
                co, *_ = np.linalg.lstsq(A, y, rcond=None)
                res[h][name] = {"n": int(m.sum()), "bias": round(float(co[0]), 3), "scale_level_part": round(float(1 + co[1]), 3), "scale_water_part": round(float(1 + co[2]), 3), "sd_levelpart": round(float(xf.std()), 3), "sd_waterpart": round(float(xw.std()), 3)}
        return res

    def attenuation(self):
        fan = self.o["x_fan_rpm"]
        res = {}
        for h in (90, 120):
            mean = np.roll(pd.Series(fan).rolling(h + 1).mean().to_numpy(), -h)
            ratio = (np.where(fan > 50, mean / np.where(fan > 50, fan, 1.0), 1.0)) ** 1.2
            res[h] = {}
            for name, (a, b) in self.spans.items():
                m = self.off.h[h]["elig"] & self.off.span(a, b) & np.isfinite(ratio)
                if m.sum() < 200:
                    continue
                d = self.off.h[h]
                x0, x1 = d["resp"][m], d["resp"][m] * ratio[m]
                res[h][name] = {"origin": Offline.ls(d["resid"][m], x0), "window_mean_fan": Offline.ls(d["resid"][m], x1), "within_window_fan_sd_rpm": round(float((mean[m] - fan[m]).std()), 2), "origin_fan_sd_rpm": round(float(fan[m].std()), 2)}
        return res

    def tight_hold(self):
        fan = self.o["x_fan_rpm"]
        res = {}
        for h in (90, 120):
            rng = np.roll(pd.Series(fan).rolling(h + 1).max().to_numpy() - pd.Series(fan).rolling(h + 1).min().to_numpy(), -h)
            res[h] = {}
            for name in ("quiet", "excited"):
                a, b = self.spans[name]
                for lo, hi in [(0, 10), (10, 25), (25, 50), (50, 100)]:
                    m = self.off.h[h]["elig"] & self.off.span(a, b) & (rng >= lo) & (rng < hi)
                    res[h][f"{name}_{lo}_{hi}"] = Offline.ls(self.off.h[h]["resid"][m], self.off.h[h]["resp"][m])
        return res

    def ta_scan(self):
        res = {}
        for h in (90, 120):
            res[h] = {}
            for ta in (15.0, 20.0, 23.34, 26.0, 28.0, 30.0):
                row = {}
                rss = 0.0
                for name, (a, b) in self.spans.items():
                    m = self.off.h[h]["elig"] & self.off.span(a, b) & (np.abs(self.o["x_water"] - self.ta) > 1.0)
                    if m.sum() < 200:
                        continue
                    base = self.off.h[h]["resp"][m] / (self.o["x_water"][m] - self.ta)
                    x = base * (self.o["x_water"][m] - ta)
                    y = self.off.h[h]["resid"][m]
                    row[name] = Offline.ls(y, x)["scale"]
                m = self.off.h[h]["elig"] & self.off.span("2020-01-03", "2020-01-23") & (np.abs(self.o["x_water"] - self.ta) > 1.0)
                base = self.off.h[h]["resp"][m] / (self.o["x_water"][m] - self.ta)
                x = base * (self.o["x_water"][m] - ta)
                y = self.off.h[h]["resid"][m]
                A = np.column_stack([np.ones(m.sum()), x])
                co, *_ = np.linalg.lstsq(A, y, rcond=None)
                row["rmse_global"] = round(float(np.sqrt(((y - A @ co) ** 2).mean())), 4)
                row["global_scale"] = round(float(1 + co[1]), 3)
                res[h][ta] = row
        return res


class Fidelity:
    def __init__(self, out, cfg=CFG):
        self.o, self.cfg = out, cfg

    def rmse(self, a, b, correct=None):
        res = {}
        o = self.o
        sel = Selector(o, self.cfg)
        ep = sel.origin_epoch()
        d0 = int(pd.Timestamp(a, tz="UTC").timestamp())
        d1 = int(pd.Timestamp(b, tz="UTC").timestamp())
        span = (ep >= d0) & (ep < d1)
        for h in self.cfg["horizons"]:
            d = sel.horizon(h)
            m = span & np.isfinite(d["resid"]) & np.isfinite(o[f"v{h}"]) & (np.abs(d["resid"]) < 4)
            e = d["resid"][m]
            res[h] = {"n": int(m.sum()), "rmse": round(float(np.sqrt(np.mean(e ** 2))), 4), "mean": round(float(e.mean()), 4)}
        return res


def self_run(cfg):
    if not cfg["use_ray"]:
        return Replay(cfg).run()
    import ray
    ray.init(address="auto", ignore_reinit_error=True, logging_level="ERROR")
    task = ray.remote(num_cpus=cfg["ray_cpus"], memory=cfg["ray_mem"])(lambda c: Replay(c).run())
    return ray.get(task.remote(cfg))


class Fixture:
    def __init__(self, scorer, cfg=CFG):
        self.sc, self.cfg = scorer, cfg

    def rows(self, h, vc):
        s = self.sc.series[h]
        fx = self.cfg["fixture"]
        k = s.sched[(s.ep[s.sched] >= self.sc.off.day(fx["from"]) - h) & (s.ep[s.sched] < self.sc.off.day(fx["to"]) - h)]
        sd = pd.Series(s.xw[k]).rolling(fx["updates"]).std().to_numpy()
        end = int(np.nanargmax(sd))
        k = k[end - fx["updates"] + 1:end + 1]
        est = Est({**self.cfg["est"], **vc, "rls": self.cfg["rls"], "h": h})
        rows = []
        for i in k:
            ratio = float(s.xw[i] / s.x0[i]) if s.x0[i] != 0.0 else 1.0
            b, sc_, n, sat, al, ka = est.update(s.resid[i] - (s.xw[i] - s.x0[i]), s.xw[i], s.rng[i], s.ep[i] + h, s.x0[i])
            xh = al + ka * s.x0[i]
            rows.append([int(s.ep[i] + h), float(s.resid[i]), float(s.x0[i]), ratio, b, sc_, al, ka, *est.R, int(sat), b + sc_ * s.x0[i], b + sc_ * xh + (xh - s.x0[i]), b + sc_ * (s.x0[i] + 1.0) + (b + sc_ * xh + (xh - s.x0[i]) - b - sc_ * s.x0[i])])
        return rows

    def write(self, path):
        vc = self.cfg["variants"][self.cfg["winner"]]
        fx = self.cfg["fixture"]
        cols = ["epoch", "resid", "x0", "ratio", "bias", "s", "alpha", "kappa", "r00", "r01", "r11", "sat", "delta_plain", "delta_direct", "delta_planner_plus1"]
        body = {"columns": cols, "config": {k: vc[k] for k in ("sig_p2", "q_ref", "kappa_eps")}, "horizons": {str(h): self.rows(h, vc) for h in fx["horizons"]}}
        txt = json.dumps(body, separators=(",", ":"), default=lambda v: float(v))
        open(path, "w").write(txt)


class Report:
    def __init__(self, rows, cfg=CFG):
        self.rows, self.cfg = rows, cfg

    def line(self, name, r):
        c1 = "/".join(f"{r['C1'][h]['worst_scale_dev']:.2f}~{r['C1'][h]['worst_bias']:.2f}" for h in r["C1"])
        c2 = "/".join("F" if r["C2"][h]["fired"] else "-" for h in r["C2"])
        ok = r["ok"]
        c3, c4 = r["C3_summary"], r["C4"]
        return f"| {name} | {c1} ({'ok' if ok['C1'] else 'FAIL'}) | {c2} ({'ok' if ok['C2'] else 'FAIL'}) | held {c3['max_corr_minus_raw']:+.4f} / {c3['max_corr_minus_deployed']:+.4f}, unfiltered {c3['unfiltered_max_corr_minus_raw']:+.4f} / {c3['unfiltered_max_corr_minus_deployed']:+.4f} ({'ok' if ok['C3'] else 'FAIL'}) | quiet sens120 {r['sens'][120]['planner_median']:.2f}/{r['sens'][120]['planner_min']:.2f} | {c4['worst_track_err_24h']:.3f} / {c4['worst_quiet_dev']:.3f} ({'ok' if ok['C4'] else 'FAIL'}) | cold {r['C1cold']['worst_scale_dev']:.2f} ({'ok' if ok['C1cold'] else 'FAIL'}) | {'ok' if r['pass_all'] else 'FAIL'} |"

    def write(self, path, gate):
        head = ["| variant | C1 worst scale dev~bias at 30/60/90/120 s | C2 drift flag per h | C3 max(corr-raw) / max(corr-deployed) K, held and unfiltered | planner fan sensitivity at 120 s, quiet period, median/min | C4 track err 24h / quiet dev | cold-start scale dev | all |", "|---|---|---|---|---|---|---|---|"]
        w = self.cfg["winner"]
        txt = ["# Estimator variants vs C1..C6", "", "C6 for all variants: scalar 2x2 algebra per update; window-mean regressor reuses the ring (fan rpm per sample), one powf per ring sample per horizon per update (<=121 x 4 per 10 s), no extra model evaluations.", ""] + head + [self.line(n, r) for n, r in self.rows.items()]
        txt += ["", f"winner: {w} {json.dumps(self.cfg['variants'][w])}", "", "gate before/after (fraction of updates classified quiet, var<0.0025):", "```", json.dumps(gate, indent=1), "```", ""]
        open(path, "w").write(chr(10).join(txt))


LIVE = {
    "out": os.path.join(ROOT, "models", "live_skill.json"),
    "duck": {"threads": 2, "memory_limit": "3GB"},
    "from": "2020-01-08",
    "channels": {"water": "d5next/water/temp", "shown": "daisyloop/forecast/water", "raw": "daisyloop/forecast/water_raw", "delta": "daisyloop/correction/120/delta", "cpu": "/intelcpu/0/power/0", "gpu": "nvml/0/power"},
    "horizon": 120,
    "logged_horizons": [120],
    "step_w": 50.0,
    "step_win": 10,
    "onset_pad": 180,
    "start_gap": 120,
    "start_secs": 1800,
    "last_days": 7,
    "last10": 10,
    "boot": 5000,
    "seed": 0,
    "alpha": 0.05,
    "min_rows": 600,
    "regimes": ("all", "steady", "onset", "start"),
}


class LiveSkill:
    def __init__(self, cfg=LIVE):
        self.cfg = cfg

    def frame(self):
        from lake import RangeLake
        c = self.cfg
        lake = RangeLake()
        lake.con.execute(f"set threads={c['duck']['threads']}; set memory_limit='{c['duck']['memory_limit']}'")
        t0 = pd.Timestamp(c["from"], tz="UTC").timestamp() - 7200
        lake.refresh(t0)
        names = c["channels"]
        sel = ", ".join(f"avg(value) filter (where channel = '{ch}') as {k}" for k, ch in names.items())
        inl = ", ".join(f"'{ch}'" for ch in names.values())
        sql = f"select cast(floor(epoch(ts)) as bigint) as t, {sel} from telemetry where ts >= to_timestamp({t0 + 7200}) and channel in ({inl}) group by 1 order by 1"
        return lake.con.execute(sql).df()

    def prepare(self, raw):
        c = self.cfg
        d = raw.set_index("t").reindex(np.arange(raw["t"].min(), raw["t"].max() + 1))
        d.index.name = "t"
        d["power"] = d["cpu"] + d["gpu"]
        w = c["step_win"]
        ahead = d["power"].rolling(w, min_periods=w // 2).mean().shift(-w)
        behind = d["power"].rolling(w, min_periods=w // 2).mean()
        step = (ahead - behind) > c["step_w"]
        onset = step.rolling(2 * c["onset_pad"] + 1, center=True, min_periods=1).max().fillna(0).astype(bool)
        seen = d["shown"].notna()
        tt = d.index.to_series()
        last = tt.where(seen).ffill()
        gap = (tt - last.shift(1)).where(seen)
        restart = seen & ((gap > c["start_gap"]) | (last.shift(1).isna() & seen))
        since = tt.where(restart).ffill()
        start = (tt - since) <= c["start_secs"]
        d["regime"] = np.where(start.fillna(False), "start", np.where(onset, "onset", "steady"))
        h = c["horizon"]
        d["future"] = d["water"].shift(-h)
        d["day"] = pd.to_datetime(d.index, unit="s", utc=True).strftime("%Y-%m-%d")
        ok = d[["water", "shown", "future"]].notna().all(axis=1)
        d["ok"] = ok
        d["e_shown"] = d["shown"] - d["future"]
        d["e_raw"] = d["raw"] - d["future"]
        d["e_pers"] = d["water"] - d["future"]
        return d

    @staticmethod
    def stats(g):
        out = {"n": int(len(g))}
        for k in ("shown", "raw", "pers"):
            e = g[f"e_{k}"].dropna()
            out[f"rmse_{k}"] = float(np.sqrt((e ** 2).mean())) if len(e) else None
            out[f"sse_{k}"] = float((e ** 2).sum())
        out["ratio_shown"] = out["rmse_shown"] / out["rmse_pers"] if out["n"] and out["rmse_pers"] else None
        out["ratio_raw"] = out["rmse_raw"] / out["rmse_pers"] if out["rmse_raw"] is not None and out["rmse_pers"] else None
        return out

    def daily(self, d):
        ok = d[d["ok"]]
        out = {}
        for day, g in ok.groupby("day"):
            row = {r: self.stats(g if r == "all" else g[g["regime"] == r]) for r in self.cfg["regimes"]}
            out[day] = row
        return out

    def pooled(self, daily, days, regime):
        sse = {k: sum(daily[x][regime][f"sse_{k}"] for x in days) for k in ("shown", "raw", "pers")}
        n = sum(daily[x][regime]["n"] for x in days)
        out = {"days": len(days), "n": n}
        if not n:
            return out
        for k, v in sse.items():
            out[f"rmse_{k}"] = float(np.sqrt(v / n))
        out["ratio_shown"] = out["rmse_shown"] / out["rmse_pers"]
        out["ratio_raw"] = out["rmse_raw"] / out["rmse_pers"] if sse["raw"] else None
        return out

    def boot(self, daily, days, regime):
        c = self.cfg
        rows = [(daily[x][regime]["sse_shown"], daily[x][regime]["sse_pers"], daily[x][regime]["n"]) for x in days if daily[x][regime]["n"]]
        a = np.array(rows, dtype=float)
        rng = np.random.default_rng(c["seed"])
        idx = rng.integers(0, len(a), size=(c["boot"], len(a)))
        s, p = a[idx, 0].sum(axis=1), a[idx, 1].sum(axis=1)
        r = np.sqrt(s / p)
        lo, hi = np.quantile(r, [c["alpha"] / 2, 1 - c["alpha"] / 2])
        return [float(lo), float(hi)]

    def verdict(self, d, daily):
        c = self.cfg
        full = sorted(x for x in daily if daily[x]["all"]["n"] >= c["min_rows"])
        today = d["day"].iloc[-1]
        full = [x for x in full if x != today]
        last7, last10 = full[-c["last_days"]:], full[-c["last10"]:]
        worse = [x for x in last7 if daily[x]["all"]["ratio_shown"] > 1]
        pool = self.pooled(daily, last10, "all")
        ci = self.boot(daily, last10, "all")
        pool["ci"] = ci
        degraded = len(worse) >= 4 or (pool["ratio_shown"] > 1 and ci[0] > 1)
        fine = pool["ratio_shown"] < 1 and ci[1] < 1
        v = "live forecast degraded" if degraded else "live forecast fine" if fine else "inconclusive"
        return {"verdict": v, "last7": last7, "last7_worse_than_persistence": worse, "last10": last10, "last10_pooled": pool}

    def run(self):
        c = self.cfg
        d = self.prepare(self.frame())
        daily = self.daily(d)
        v = self.verdict(d, daily)
        regimes = {r: {"last10": {**self.pooled(daily, v["last10"], r), "ci": self.boot(daily, v["last10"], r) if sum(daily[x][r]["n"] > 0 for x in v["last10"]) > 1 else None}, "all_days": self.pooled(daily, list(daily), r)} for r in c["regimes"]}
        ok = d[d["ok"] & d["raw"].notna() & d["delta"].notna()]
        check = float((ok["shown"] - ok["raw"] - ok["delta"]).abs().mean())
        out = {"criterion": "degraded: shown 120 s RMSE worse than persistence on >=4 of last 7 full UTC days, or pooled over last 10 full days ratio>1 with day-block bootstrap 95% CI above 1; fine: ratio<1 with CI below 1; else inconclusive", "horizons_logged": c["logged_horizons"], "note_30s": "only the daemon horizon (120 s) is logged as forecast/water and forecast/water_raw; no 30 s forecast exists in the logs", "regime_defs": {"onset": f"+-{c['onset_pad']} s of a rise of the {c['step_win']} s mean CPU+GPU power by more than {c['step_w']} W", "start": f"first {c['start_secs']} s after the first logged forecast following a gap above {c['start_gap']} s", "steady": "rest"}, **v, "regimes": regimes, "mean_abs_shown_minus_raw_minus_delta": check, "daily": daily}
        json.dump(out, open(c["out"], "w"), indent=1, default=str)
        return {k: out[k] for k in ("verdict", "last7_worse_than_persistence", "last10_pooled")}


def main():
    if os.environ.get("DRIFT_LIVE") == "1":
        return LiveSkill().run()
    cfg = CFG
    os.makedirs(cfg["out"], exist_ok=True)
    os.makedirs(cfg["cache"], exist_ok=True)
    cache = os.path.join(cfg["out"], "replay.npz")
    path = os.path.join(cfg["out"], "drift_report.json")
    t0 = time.time()
    if not os.path.exists(cache):
        np.savez(cache, **self_run(cfg))
    out = dict(np.load(cache))
    off = Offline(out, cfg)
    if os.environ.get("DRIFT_DIAG") == "1" or not os.path.exists(path):
        rep = {"golden": Replay(cfg).golden(out), "rows": int(len(out["x_water"])), "k0": int(out["k0"][0])}
        hy = Hypotheses(off, cfg)
        for name in ("reproduce", "periods", "daily", "pump_levels", "pump_fine", "confounding", "dynamics", "fan_levels", "shape"):
            rep[name] = getattr(hy, name)()
        idn = Identifiability(off, cfg)
        rep["boot"] = {f"{h}_{a}": idn.boot(h, a, b) for h in (90, 120) for a, b in (("2020-01-17", "2020-01-23"), ("2020-01-08", "2020-01-14"), ("2020-01-14", "2020-01-17"))}
        rep["placebo"] = {h: idn.placebo(h, "2020-01-17", "2020-01-23") for h in (90, 120)}
        rep["mean_resid_quiet"] = idn.mean_resid("2020-01-17", "2020-01-23")
        rep["global_fit"] = idn.global_fit()
        dc = Decomp(off, cfg)
        rep["decomp"] = dc.split()
        rep["ta_scan"] = dc.ta_scan()
        rep["attenuation"] = dc.attenuation()
        rep["tight_hold"] = dc.tight_hold()
        rep["rmse_recent"] = Fidelity(out, cfg).rmse(cfg["since"], "2020-01-23")
        rep["rmse_train"] = Fidelity(out, cfg).rmse("2020-01-03", "2020-01-08")
    else:
        rep = json.load(open(path))
    sc = Scorer(off, cfg)
    if os.environ.get("DRIFT_FIXTURE") == "1":
        Fixture(sc, cfg).write(cfg["fixture"]["path"])
        return cfg["fixture"]["path"]
    rep["gate"] = Gate(sc, cfg).report()
    rep["estimators"] = sc.table(cfg["variants"])
    rep["winner"] = {"name": cfg["winner"], "cfg": cfg["variants"][cfg["winner"]], "est_defaults": cfg["est"]}
    rep["secs"] = round(time.time() - t0)
    json.dump(rep, open(path, "w"), indent=1, default=str)
    Report(rep["estimators"], cfg).write(os.path.join(cfg["out"], "estimator.md"), rep["gate"])
    return path


if __name__ == "__main__":
    print(main())
