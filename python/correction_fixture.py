import json
import os
import sys
from types import SimpleNamespace

import numpy as np
import pandas as pd

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import drift

CFG = {
    "seed": 7,
    "start_epoch": 1790000000,
    "updates": 640,
    "step_secs": 10,
    "horizons": [60, 120],
    "fan_rpm": (500.0, 1400.0),
    "fan_hold_secs": (400, 1500),
    "fan_ripple_rpm": 6.0,
    "response_level": -0.5,
    "response_slow": (0.35, 6000.0),
    "response_fan": 0.0008,
    "bias": 0.04,
    "gains": [(0.0, 1.0), (0.5, 0.75)],
    "noise": 0.03,
    "out": os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "models", "fixtures", "correction_stream.json"),
}


class SyntheticSeries:
    def __init__(self, cfg, h, rng):
        self.h = h
        n = cfg["updates"] * cfg["step_secs"] + h + 1
        fan = np.empty(n)
        i = 0
        while i < n:
            hold = int(rng.integers(*cfg["fan_hold_secs"]))
            fan[i:i + hold] = rng.uniform(*cfg["fan_rpm"])
            i += hold
        fan += cfg["fan_ripple_rpm"] * rng.standard_normal(n)
        m = n - h
        t = np.arange(m)
        p = fan ** drift.CFG["fan_exp"]
        fs = pd.Series(fan)
        mean = pd.Series(p).rolling(h + 1).mean().to_numpy()[h:]
        ratio = np.clip(mean / p[:m], 0.5, 2.0)
        rng_w = (fs.rolling(h + 1).max() - fs.rolling(h + 1).min()).to_numpy()[h:]
        amp, per = cfg["response_slow"]
        x0 = (h / 120.0) * (cfg["response_level"] + amp * np.sin(2 * np.pi * t / per) + cfg["response_fan"] * (fan[:m] - 900.0))
        xw = x0 * ratio
        gain = np.ones(m)
        for frac, g in cfg["gains"]:
            gain[t >= int(frac * m)] = g
        resid = cfg["bias"] + (gain - 1.0) * xw + (xw - x0) + cfg["noise"] * rng.standard_normal(m)
        self.ep = cfg["start_epoch"] + t
        self.x0, self.xw, self.resid, self.rng = x0, xw, resid, rng_w
        self.sched = np.arange(0, m, cfg["step_secs"])


class SyntheticFixture:
    def __init__(self, cfg=CFG):
        self.cfg = cfg

    def write(self):
        c = self.cfg
        rng = np.random.default_rng(c["seed"])
        series = {h: SyntheticSeries(c, h, rng) for h in c["horizons"]}
        dcfg = dict(drift.CFG)
        dcfg["fixture"] = {"from": 0, "to": 1 << 40, "updates": 500, "horizons": c["horizons"], "path": c["out"]}
        scorer = SimpleNamespace(series=series, off=SimpleNamespace(day=lambda v: v))
        drift.Fixture(scorer, dcfg).write(c["out"])
        return os.path.abspath(c["out"])


if __name__ == "__main__":
    print(SyntheticFixture().write())
