import os
import duckdb
import numpy as np
import stepsim as S


def make(tmp_path, rpm):
    ts = np.arange(len(rpm), dtype=float) + 1.8e9
    rows = []
    for ch, vals in (("d5next/fan/rpm", rpm), ("d5next/fan/duty", rpm), ("d5next/pump/rpm", [2000.0] * len(rpm)), ("d5next/pump/duty", [20.0] * len(rpm)), ("d5next/water/temp", [30.0] * len(rpm))):
        rows += [(float(t), ch, float(v)) for t, v in zip(ts, vals)]
    con = duckdb.connect()
    con.execute("create table x(t double, channel varchar, value double)")
    con.executemany("insert into x values (?,?,?)", rows)
    path = os.path.join(tmp_path, "d.parquet")
    con.execute(f"copy (select to_timestamp(t) ts, channel, value from x) to '{path}' (format parquet)")
    return path


def test_counts_one_move_per_step(tmp_path):
    rpm = [1000.0] * 100 + [1200.0] * 100
    cfg = dict(S.MOVES, data=make(str(tmp_path), rpm).replace("\\", "/"), min_day_s=1)
    moves, loud, water = S.MoveScorecard(cfg).daily()
    assert sum(v[1] for v in moves[("fan", "rpm")].values()) == 1
    assert sum(v[1] for v in moves[("pump", "rpm")].values()) == 0


def test_loudness_and_bootstrap():
    assert abs(S.MoveScorecard.loudness({"a": (10, 1.0, 1460.0)})) < 1e-9
    sc = S.MoveScorecard()
    lo, hi = sc.bootstrap({"a": 1.0, "b": 1.0}, {"a": 2.0, "b": 2.0})
    assert lo == hi == 2.0


def test_back_to_back_duty_steps_are_counted_separately(tmp_path):
    rpm = [1000.0] * 50 + [1100.0] * 2 + [1210.0] * 2 + [1330.0] * 50
    cfg = dict(S.MOVES, data=make(str(tmp_path), rpm).replace("\\", "/"), min_day_s=1)
    moves, loud, water = S.MoveScorecard(cfg).daily()
    assert sum(v[1] for v in moves[("fan", "duty")].values()) == 3
    assert sum(v[1] for v in moves[("fan", "rpm")].values()) == 1


def fixture():
    import json
    with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "models", "fixtures", "settle_series.json")) as f:
        return json.load(f)


def count(cfg, rpm):
    st = S.SettleCounter(cfg)
    return sum(st.push(i, v) for i, v in enumerate(rpm))


def test_settle_counter_matches_shared_fixture():
    fx = fixture()
    for case in fx["cases"]:
        assert count(fx["cfg"], case["rpm"]) == case["expected"], case["name"]


def test_settle_counter_config_matches_moves():
    fx = fixture()
    assert all(S.MOVES[k] == v for k, v in fx["cfg"].items())


def test_ramp_down_and_up_count_equally():
    fx = {c["name"]: c for c in fixture()["cases"]}
    assert count(fixture()["cfg"], fx["down_ramp"]["rpm"]) == count(fixture()["cfg"], fx["up_ramp"]["rpm"]) == 1
