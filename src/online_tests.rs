use super::*;
use crate::model::Live;
use crate::correct::Rls;

const COLD_W: f64 = 17.0;
const HORIZON: usize = 120;

struct Run {
    rig: Rig,
    world: Option<plan::XgbWorld>,
    plant: Rc<RefCell<Plant>>,
    feed: Rc<Cell<(f64, f64)>>,
    rng: Noise,
    noise: f64,
    fan_cal: Calibration,
    profile: Profile,
    t: usize,
}

impl Run {
    fn new(spec: PlantSpec, profile: Profile, tweak: impl Fn(&mut Config)) -> Run {
        let plant = Rc::new(RefCell::new(Plant::new(spec)));
        let feed = Rc::new(Cell::new((0.0, 0.0)));
        let (mut rig, mut world) = plan::rig(plan::Kind::Biased, &plant, &feed, tweak);
        plant.borrow_mut().retarget(30.0);
        rig.water = 30.0;
        for _ in 0..5 {
            plan::advance(&mut rig, &mut world, 0.0);
        }
        rig.active("d5.fan");
        rig.active("d5.pump");
        Run { rig, world, plant, feed, rng: Noise(88172645463325252), noise: SENSOR_NOISE, fan_cal: ChannelConfig::defaults(ControlKind::Fan).calibration(), profile, t: 0 }
    }

    fn tick(&mut self, garbage: impl Fn(usize, f64) -> Option<f64>) -> f64 {
        let r = self.rig.sim.report();
        let s = Spec::FAN;
        let fan_rpm = self.fan_cal.rpm(if r[s.mode()] == 0 { be16(&r, s.preset()) as f64 / 100.0 } else { 90.0 });
        let power = self.profile.power(self.t);
        self.feed.set((power, fan_rpm));
        self.plant.borrow_mut().step(power, fan_rpm);
        self.rig.extra = vec![(CPU_POWER, power), (GPU_POWER, 0.0), (PUMP_POWER, 5.0)];
        let clean = ((self.plant.borrow().reading() + self.rng.gauss(self.noise)) * 100.0).round() / 100.0;
        self.rig.water = garbage(self.t, clean).unwrap_or(clean);
        self.rig.cpu = self.rig.water + 15.0 + 0.1 * power;
        plan::advance(&mut self.rig, &mut self.world, fan_rpm);
        self.t += 1;
        fan_rpm
    }

    fn bounded(&self) -> bool {
        let c = &self.rig.c.cfg.correction;
        self.rig.c.corr.state().values().all(|r: &Rls| r.bounded(c))
    }
}

fn no_garbage(_: usize, _: f64) -> Option<f64> {
    None
}

fn cfg(c: &mut Config, on: bool) {
    c.control.plan_secs = 5.0;
    c.control.correction.enabled = on;
}

fn biased_spec() -> PlantSpec {
    PlantSpec { cold_w: COLD_W, ..PlantSpec::MEASURED }
}

fn load() -> Profile {
    Profile::Square(60.0, 160.0, 900, 900)
}

fn rmse(v: &[f64]) -> f64 {
    (v.iter().map(|x| x * x).sum::<f64>() / v.len().max(1) as f64).sqrt()
}

fn scored(cold_w: f64) -> ((f64, f64, usize), (f64, f64, usize), Vec<(u32, Rls)>) {
    let mut run = Run::new(PlantSpec { cold_w, ..PlantSpec::MEASURED }, load(), |c| cfg(c, true));
    let mut samples: Vec<(usize, f64, f64)> = Vec::new();
    let (mut waters, mut fans): (Vec<f64>, Vec<f64>) = (vec![], vec![]);
    for t in 0..8 * 3600 {
        let fan = run.tick(no_garbage);
        waters.push(run.plant.borrow().reading());
        fans.push(fan);
        if run.rig.c.last_decision == Some(run.rig.now) {
            if let (Some(c), Some(r)) = (run.rig.c.shown, run.rig.c.shown_raw) {
                samples.push((t, c, r));
            }
        }
    }
    let profile = load();
    let held = |t: usize| (t..=t + HORIZON).all(|k| (fans[k] - fans[t]).abs() < 1.0 && profile.power(k) == profile.power(t));
    let score = |only_held: bool| {
        let (mut e_c, mut e_r) = (vec![], vec![]);
        for (t, c, r) in &samples {
            if *t >= 6 * 3600 && t + HORIZON < waters.len() && (!only_held || held(*t)) {
                e_c.push(c - waters[t + HORIZON]);
                e_r.push(r - waters[t + HORIZON]);
            }
        }
        (rmse(&e_c), rmse(&e_r), e_c.len())
    };
    assert!(run.bounded());
    (score(true), score(false), run.rig.c.corr.state().iter().map(|(h, s)| (*h, *s)).collect())
}

#[test]
fn a_biased_plant_corrected_120_s_water_rmse_over_hours_6_to_8_is_at_most_half_of_the_uncorrected_in_held_windows() {
    let ((c, r, n), (ca, ra, na), state) = scored(COLD_W);
    println!("A plant with {COLD_W} W extra heat below 1000 rpm, hours 6-8, windows with fan and load held 120 s: corrected {c:.4} uncorrected {r:.4} ratio {:.3} (n {n}); all windows incl. fan moves {ca:.4}/{ra:.4} (n {na})", c / r);
    for (h, s) in &state {
        println!("A state h {h}: bias {:.3} scale {:.3} n {} rejected {}", s.theta[0], 1.0 + s.theta[1], s.n, s.rejected);
    }
    assert!(n > 100 && c <= 0.5 * r, "corrected {c} uncorrected {r}");
}

#[test]
fn a_plant_without_bias_is_left_alone_by_the_correction() {
    let ((c, r, n), _, state) = scored(0.0);
    println!("A control, no bias: corrected {c:.4} uncorrected {r:.4} (n {n})");
    assert!(n > 100 && c <= r * 1.05 + 0.002, "{c} {r}");
    assert!(state.iter().all(|(_, s)| s.theta[0].abs() < 0.02 && s.theta[1].abs() < 0.02), "{state:?}");
}

#[test]
fn c_garbage_only_leaves_the_corrector_idle_and_the_planner_equal_to_the_uncorrected_one() {
    let garbage = |t: usize, clean: f64| match t % 600 {
        0..=199 => Some(f64::NAN),
        200..=399 => Some(33.3),
        _ => Some(if t / 5 % 2 == 0 { clean + 7.0 } else { clean }),
    };
    let profile = Profile::Square(60.0, 160.0, 300, 300);
    let (mut a, mut b) = (Run::new(PlantSpec::MEASURED, profile, |c| cfg(c, true)), Run::new(PlantSpec::MEASURED, profile, |c| cfg(c, false)));
    let mut compared = 0;
    for t in 0..2 * 3600 {
        a.tick(garbage);
        b.tick(garbage);
        let (pa, pb) = (a.rig.c.plan.map(|p| (p.0.fan_rpm, p.0.pump_rpm)), b.rig.c.plan.map(|p| (p.0.fan_rpm, p.0.pump_rpm)));
        let (da, db) = (a.rig.c.chans.iter().map(|c| c.duty_cmd).collect::<Vec<_>>(), b.rig.c.chans.iter().map(|c| c.duty_cmd).collect::<Vec<_>>());
        assert!(pa == pb && da == db && a.bounded(), "t {t}: {pa:?} {pb:?} {da:?} {db:?}");
        compared += pa.is_some() as usize;
    }
    assert!(compared > 500);
    assert!(a.rig.c.corr.state().values().all(|r| r.n == 0 && r.theta == [0.0, 0.0]));
}

#[test]
fn c_after_a_clean_learning_phase_garbage_keeps_bias_and_scale_inside_their_bounds_and_the_plant_safe() {
    let garbage = |t: usize, clean: f64| {
        if t < 3 * 3600 {
            return None;
        }
        match (t - 3 * 3600) % 900 {
            0..=119 => Some(f64::NAN),
            120..=299 => Some(clean + if t % 11 < 5 { 9.0 } else { -9.0 }),
            300..=599 => Some(34.0),
            _ => Some(if t % 3 == 0 { f64::NAN } else { clean + 2.0 }),
        }
    };
    let mut a = Run::new(biased_spec(), load(), |c| cfg(c, true));
    let mut peak: f64 = 0.0;
    for _ in 0..5 * 3600 {
        a.tick(garbage);
        peak = peak.max(a.plant.borrow().t1);
        assert!(a.bounded(), "t {} {:?}", a.t, a.rig.c.corr.state());
    }
    let learned = a.rig.c.corr.state().get(&120).copied().unwrap();
    assert!(learned.n > 200 && learned.theta[0].abs() <= 1.0 && (0.5..=1.5).contains(&(1.0 + learned.theta[1])));
    assert!(peak < a.rig.c.cfg.water_limit);
}

const OWNER_NOISE: f64 = 0.01;

fn owner_set(c: &mut Config, target: f64) {
    (c.control.water_target, c.control.fan_start_water, c.control.fan_stop_water) = (Some(target), Some(33.0), Some(31.5));
    (c.control.water_plan_limit, c.control.weight_span_k) = (Some(34.5), Some(1.0));
    c.control.plan_secs = 5.0;
}

struct Owner {
    writes: usize,
    swings: usize,
    late: usize,
    changes: usize,
    mean: f64,
    peak: f64,
    fallback: bool,
}

fn owner_day(spec: PlantSpec, profile: Profile, on: bool, target: f64) -> Owner {
    let mut run = Run::new(spec, profile, move |c| {
        owner_set(c, target);
        c.control.correction.enabled = on;
    });
    run.noise = OWNER_NOISE;
    let (mut tail, mut peak) = (vec![], 0.0f64);
    let (mut last, mut dir, mut swings, mut late, mut changes) = (None::<f64>, 0.0f64, 0usize, 0usize, 0usize);
    for t in 0..24 * 3600 {
        changes += (t >= 12 * 3600 && profile.power(t) != profile.power(t - 1)) as usize;
        run.tick(no_garbage);
        peak = peak.max(run.plant.borrow().t1);
        if t >= 12 * 3600 {
            tail.push(run.plant.borrow().reading());
        }
        if let Some(d) = run.rig.c.chans[0].duty_cmd {
            match last {
                Some(l) if (d - l).abs() >= 10.0 => {
                    if dir != 0.0 && (d - l).signum() != dir {
                        swings += 1;
                        if t >= 12 * 3600 {
                            late += 1;
                        }
                    }
                    dir = (d - l).signum();
                    last = Some(d);
                }
                None => last = Some(d),
                _ => {}
            }
        }
    }
    Owner { writes: run.rig.sim.duty_sets().len(), swings, late, changes, mean: tail.iter().sum::<f64>() / tail.len() as f64, peak, fallback: run.rig.c.chans.iter().any(|c| c.fallback.is_some()) }
}

#[test]
fn the_planner_holds_the_water_near_the_target_without_chatter_in_simulation() {
    let cc: ControlConfig = toml::from_str("water_target = 34.0\n").unwrap();
    assert!(cc.validate().is_ok());
    let rig = Rig::new((true, true), 3.0, |c| owner_set(c, 34.0));
    assert_eq!((rig.c.cfg.target, rig.c.cfg.fan_start(), rig.c.cfg.fan_stop()), (34.0, 33.0, 31.5));
    let legacy: ControlConfig = toml::from_str(&["water_plan_limit = 34.5", "weight_span_k = 1.0", "fan_start_water = 33.0", "fan_stop_water = 31.5"].join("\n")).unwrap();
    assert_eq!(legacy.default_target(), 34.0);
    let defaults = ControlConfig::default();
    assert_eq!((defaults.target_min, defaults.target_max), (32.0, 36.0));
    for target in [32.0, 33.0, 34.0, 35.0, 36.0] {
        let mut loads = vec![("60 W", PlantSpec::MEASURED, Profile::Constant(60.0)), ("120 W", PlantSpec::MEASURED, Profile::Constant(120.0)), ("square 60/160 W", PlantSpec::MEASURED, Profile::Square(60.0, 160.0, 900, 900))];
        if target <= 34.0 {
            loads.push(("17 W bias, 120 W", biased_spec(), Profile::Constant(120.0)));
        }
        for (name, spec, profile) in loads {
            for on in [false, true] {
                let o = owner_day(spec, profile, on, target);
                println!("target {target} {name} correction {on}: writes {} fan swings {} late swings {} load changes {} mean water second half {:.2} peak {:.2}", o.writes, o.swings, o.late, o.changes, o.mean, o.peak);
                assert!(o.writes <= if matches!(profile, Profile::Constant(_)) { 2 * 200 } else { 30 * 200 } && o.late <= o.changes + 2 && o.peak <= target + 0.5 && !o.fallback, "{target} {name} {on}");
                if matches!(profile, Profile::Constant(_)) {
                    assert!((target - 1.0..=target + 0.35).contains(&o.mean), "{target} {name} {on} mean {}", o.mean);
                }
            }
        }
    }
}

struct History {
    channels: Vec<String>,
    data: Vec<f32>,
    k0: i64,
    rows: usize,
}

impl History {
    fn load(dir: &str) -> History {
        let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(format!("{dir}/meta.json")).unwrap()).unwrap();
        let channels: Vec<String> = meta["channels"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_string()).collect();
        let bytes = std::fs::read(format!("{dir}/data.f32")).unwrap();
        let data: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let rows = meta["rows"].as_u64().unwrap() as usize;
        assert_eq!(data.len(), rows * channels.len());
        History { channels, data, k0: meta["k0"].as_i64().unwrap(), rows }
    }
    fn row(&self, t: usize) -> &[f32] {
        let n = self.channels.len();
        &self.data[t * n..(t + 1) * n]
    }
    fn col(&self, name: &str) -> usize {
        self.channels.iter().position(|c| c == name).unwrap()
    }
    fn filled(&self, max: usize) -> History {
        let n = self.channels.len();
        let ph = self.col("daisyloop/step/phase");
        let mut data = self.data.clone();
        let mut age = vec![usize::MAX / 2; n];
        for t in 0..self.rows {
            for c in (0..n).filter(|c| *c != ph) {
                let i = t * n + c;
                if data[i].is_finite() {
                    age[c] = 0;
                } else {
                    age[c] += 1;
                    if age[c] <= max && t > 0 {
                        data[i] = data[i - n];
                    }
                }
            }
        }
        History { channels: self.channels.clone(), data, k0: self.k0, rows: self.rows }
    }
}

#[derive(Default)]
struct Bins {
    corrected: Vec<f64>,
    raw: Vec<f64>,
}

impl Bins {
    fn add(&mut self, c: f64, r: f64) {
        self.corrected.push(c);
        self.raw.push(r);
    }
    fn line(&self, name: &str) -> String {
        let (c, r) = (rmse(&self.corrected), rmse(&self.raw));
        format!("{name}: n {} corrected {c:.4} uncorrected {r:.4} change {:+.1} %", self.raw.len(), (c / r - 1.0) * 100.0)
    }
}

#[test]
#[ignore]
fn b_replay_of_the_real_history_through_the_deployed_model_and_the_correction() {
    use crate::correct::Corrector;
    use crate::model::XgbModel;
    let h = History::load(&std::env::var("DL_HIST").expect("DL_HIST"));
    let models = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("models")];
    let mut model = XgbModel::load(&models, "feature_spec_deploy.json", "model_deploy.json").unwrap();
    let cfg = crate::correct::CorrectionConfig::default();
    let dir = std::env::temp_dir().join(format!("daisyloop-replay-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut corr = Corrector::new(&cfg, &dir, model.digest());
    let inputs = model.inputs();
    let ix: Vec<usize> = inputs.iter().map(|c| h.col(c)).collect();
    let (iw, iff, ipr, ipp, icpu, igpu, iph) = (h.col("d5next/water/temp"), h.col("d5next/fan/rpm"), h.col("d5next/pump/rpm"), h.col("d5next/pump/power"), h.col("/intelcpu/0/power/0"), h.col("nvml/0/power"), h.col("daisyloop/step/phase"));
    let fin = |v: f32| v.is_finite();
    let mut last_seen = vec![i64::MIN / 2; ix.len()];
    let mut last_data = i64::MIN / 2;
    let mut contiguous_since = 0i64;
    let mut scored: Vec<(usize, f64, f64, f64, bool)> = Vec::new();
    let half = h.rows / 2;
    let mut updates_first_half = 0u32;
    let fb_ix: Vec<usize> = model.fallback_inputs().iter().filter_map(|c| inputs.iter().position(|i| i == c)).collect();
    let repeat: i64 = std::env::var("DL_REPEAT").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut counts = [0usize; 8];
    let mut drift_first: Option<usize> = None;
    let mut stale_by = vec![0usize; ix.len()];
    for t in 0..h.rows {
        if t == half {
            updates_first_half = corr.state().get(&120).map_or(0, |r| r.n);
        }
        let row = h.row(t);
        let epoch = h.k0 + t as i64;
        if !row.iter().enumerate().any(|(i, v)| i != iph && fin(*v)) {
            continue;
        }
        if epoch - last_data > 10 {
            contiguous_since = epoch;
        }
        last_data = epoch;
        let map: HashMap<String, f64> = h.channels.iter().zip(row).filter(|(c, v)| fin(**v) && c.as_str() != "daisyloop/step/phase" && (c.as_str() != "d5next/water/temp" || (5.0..=80.0).contains(&(**v as f64)))).map(|(c, v)| (c.clone(), *v as f64)).collect();
        model.observe(&map, epoch);
        for (k, c) in inputs.iter().enumerate() {
            if map.contains_key(c) {
                last_seen[k] = epoch;
            }
        }
        let water = map.get("d5next/water/temp").copied();
        let live = model.live();
        let step = fin(row[iph]);
        let stale = last_seen.iter().any(|s| epoch - s > 10);
        let ok = water.is_some() && !stale && !step && epoch - contiguous_since >= cfg.restart_hold_secs && map.contains_key("d5next/fan/rpm") && map.contains_key("d5next/pump/rpm");
        counts[0] += 1;
        counts[1] += water.is_some() as usize;
        counts[2] += (!live.is_empty()) as usize;
        counts[3] += stale as usize;
        counts[4] += step as usize;
        counts[5] += ok as usize;
        counts[6] += (ok && !live.is_empty()) as usize;
        for (k, s) in last_seen.iter().enumerate() {
            stale_by[k] += (epoch - s > 10) as usize;
        }
        counts[7] += fb_ix.iter().any(|k| epoch - last_seen[*k] > 10) as usize;
        let watts: f64 = [icpu, igpu, ipp].iter().filter(|i| fin(row[**i])).map(|i| (row[*i] as f64).max(0.0)).sum();
        let rpm = |i: usize| if fin(row[i]) { row[i] as f64 } else { f64::NAN };
        if let (Some(l), Some(w)) = (live.iter().find(|l| l.h == 120), water) {
            if t + HORIZON < h.rows && fin(h.row(t + HORIZON)[iw]) && fin(row[iff]) {
                let actual = h.row(t + HORIZON)[iw] as f64 - w;
                let corrected = l.pred + corr.delta(120, l.response);
                scored.push((t, corrected - actual, l.pred - actual, row[iff] as f64, step));
            }
        }
        corr.feed(epoch, ok, water, [rpm(iff), rpm(ipr), watts], &live);
        if drift_first.is_none() && !corr.drifting().is_empty() {
            drift_first = Some(t);
        }
        if repeat > 0 && epoch % repeat == 0 {
            corr.feed(epoch, ok, water, [rpm(iff), rpm(ipr), watts], &live);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    let edges = [0.0, 600.0, 1000.0, 1400.0, f64::INFINITY];
    let mut later = Bins::default();
    let mut later_nostep = Bins::default();
    let mut bins: Vec<Bins> = (0..4).map(|_| Bins::default()).collect();
    let mut first = Bins::default();
    for (t, c, r, fan, step) in &scored {
        if *t < half {
            first.add(*c, *r);
            continue;
        }
        later.add(*c, *r);
        if !step {
            later_nostep.add(*c, *r);
        }
        let b = (0..4).find(|b| *fan >= edges[*b] && *fan < edges[*b + 1]).unwrap();
        bins[b].add(*c, *r);
    }
    println!("B seconds: with data, water, live, stale (any input), step, ok, ok and live, hold (fallback input stale) = {counts:?}, hold share {:.2} %, repeat {repeat}", 100.0 * counts[7] as f64 / counts[0] as f64);
    println!("B stale seconds per input {:?}, fallback inputs {:?}", inputs.iter().zip(&stale_by).collect::<Vec<_>>(), model.fallback_inputs());
    println!("B drift alarm first at row {drift_first:?} of {}, horizons drifting at the end {:?}", h.rows, corr.drifting());
    println!("B history rows {} (k0 {}), scored samples {}, updates at h120 by the half {updates_first_half}", h.rows, h.k0, scored.len());
    println!("B first half {}", first.line("first half (learning)"));
    println!("B {}", later.line("later half overall"));
    println!("B {}", later_nostep.line("later half without step-test seconds"));
    for (b, name) in ["fan 0-600", "fan 600-1000", "fan 1000-1400", "fan 1400+"].iter().enumerate() {
        println!("B {}", bins[b].line(name));
    }
    for (hh, s) in corr.state() {
        println!("B final state h {hh}: bias {:.3} scale {:.3} n {} rejected {}", s.theta[0], 1.0 + s.theta[1], s.n, s.rejected);
    }
}

struct Tick {
    epoch: i64,
    ok: bool,
    water: Option<f64>,
    ctl: [f64; 3],
    live: Vec<Live>,
    fan: f64,
    pump: f64,
    pump_power: Option<f64>,
}

struct Feeder {
    model: crate::model::XgbModel,
    cols: [usize; 7],
    last_seen: Vec<i64>,
    last_data: i64,
    contiguous_since: i64,
    hold: i64,
}

impl Feeder {
    fn new(h: &History, model: crate::model::XgbModel, hold: i64) -> Feeder {
        let cols = ["d5next/water/temp", "d5next/fan/rpm", "d5next/pump/rpm", "d5next/pump/power", "/intelcpu/0/power/0", "nvml/0/power", "daisyloop/step/phase"].map(|c| h.col(c));
        Feeder { last_seen: vec![i64::MIN / 2; model.inputs().len()], model, cols, last_data: i64::MIN / 2, contiguous_since: 0, hold }
    }

    fn step(&mut self, h: &History, t: usize) -> Option<Tick> {
        self.step_row(h, h.row(t), t)
    }

    fn step_row(&mut self, h: &History, row: &[f32], t: usize) -> Option<Tick> {
        let fin = |v: f32| v.is_finite();
        let epoch = h.k0 + t as i64;
        let [_, iff, ipr, ipp, icpu, igpu, iph] = self.cols;
        if !row.iter().enumerate().any(|(i, v)| i != iph && fin(*v)) {
            return None;
        }
        if epoch - self.last_data > 10 {
            self.contiguous_since = epoch;
        }
        self.last_data = epoch;
        let map: HashMap<String, f64> = h.channels.iter().zip(row).filter(|(c, v)| fin(**v) && c.as_str() != "daisyloop/step/phase" && (c.as_str() != "d5next/water/temp" || (5.0..=80.0).contains(&(**v as f64)))).map(|(c, v)| (c.clone(), *v as f64)).collect();
        self.model.observe(&map, epoch);
        for (k, c) in self.model.inputs().iter().enumerate() {
            if map.contains_key(c) {
                self.last_seen[k] = epoch;
            }
        }
        let water = map.get("d5next/water/temp").copied();
        let stale = self.last_seen.iter().any(|s| epoch - s > 10);
        let live = self.model.live();
        let ok = water.is_some() && !stale && !fin(row[iph]) && epoch - self.contiguous_since >= self.hold && map.contains_key("d5next/fan/rpm") && map.contains_key("d5next/pump/rpm");
        let watts: f64 = [icpu, igpu, ipp].iter().filter(|i| fin(row[**i])).map(|i| (row[*i] as f64).max(0.0)).sum();
        let rpm = |i: usize| if fin(row[i]) { row[i] as f64 } else { f64::NAN };
        Some(Tick { epoch, ok, water, ctl: [rpm(iff), rpm(ipr), watts], live, fan: rpm(iff), pump: rpm(ipr), pump_power: fin(row[ipp]).then(|| row[ipp] as f64) })
    }
}

#[derive(Default)]
struct Chosen {
    epoch: Vec<i64>,
    fan_duty: Vec<f64>,
    pump_duty: Vec<f64>,
    water: Vec<f64>,
    feasible: Vec<bool>,
}

struct Variant {
    name: &'static str,
    prev: Option<(f64, f64)>,
    stopped: bool,
    out: Chosen,
}

fn pct(v: &[f64], q: f64) -> f64 {
    let mut s: Vec<f64> = v.iter().copied().filter(|x| x.is_finite()).collect();
    s.sort_by(|a, b| a.total_cmp(b));
    if s.is_empty() { f64::NAN } else { s[((s.len() - 1) as f64 * q).round() as usize] }
}

fn changes(v: &[f64], min: f64) -> usize {
    v.windows(2).filter(|w| (w[1] - w[0]).abs() >= min).count()
}

fn share(v: &[f64], f: impl Fn(f64) -> bool) -> f64 {
    v.iter().filter(|x| f(**x)).count() as f64 / v.len().max(1) as f64
}

#[test]
#[ignore]
fn f_planner_replay_over_the_real_history_with_the_live_and_the_new_correction() {
    use crate::control::ControlConfig;
    use crate::correct::Corrector;
    use crate::correct_live::{Corrected as OldCorrected, Corrector as OldCorrector};
    use crate::model::{Axis, Operating, Planner, Temps, XgbModel};
    let h = History::load(&std::env::var("DL_HIST").expect("DL_HIST"));
    let env = |k: &str, d: i64| std::env::var(k).ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(d);
    let (warm, from, to, every) = (env("DL_WARM", h.k0), env("DL_FROM", h.k0), env("DL_TO", h.k0 + h.rows as i64), env("DL_PLAN", 60));
    let target = std::env::var("DL_TARGET").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(34.0);
    let models = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("models")];
    let model = XgbModel::load(&models, "feature_spec_deploy.json", "model_deploy.json").unwrap();
    let digest = model.digest();
    let cfg = crate::correct::CorrectionConfig::default();
    let old_cfg = crate::correct_live::CorrectionConfig::default();
    let dir = std::env::temp_dir().join(format!("daisyloop-planreplay-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (mut new, mut old) = (Corrector::new(&cfg, &dir, digest), OldCorrector::new(&old_cfg, &dir.join("old"), digest));
    let mut feeder = Feeder::new(&h, model, cfg.restart_hold_secs);
    let mut cc = ControlConfig::default();
    cc.water_target = Some(target);
    cc.target = target;
    let (fc, pc) = (ChannelConfig::defaults(ControlKind::Fan), ChannelConfig::defaults(ControlKind::Pump));
    let (fcal, pcal) = (fc.calibration(), pc.calibration());
    let planner = Planner { cfg: &cc };
    let mut vars: Vec<Variant> = ["raw", "live", "new"].into_iter().map(|name| Variant { name, prev: None, stopped: false, out: Chosen::default() }).collect();
    let mut actual = Chosen::default();
    for t in (warm - h.k0).max(0) as usize..h.rows {
        let Some(k) = feeder.step(&h, t) else { continue };
        if k.epoch >= to {
            break;
        }
        if k.epoch >= from && k.epoch % every == 0 && k.ok && !k.live.is_empty() && feeder.model.ready() && k.fan.is_finite() && k.pump.is_finite() {
            let temps = Temps { water: k.water };
            let op = |rpm: f64, cal: &crate::control::Calibration, power: Option<f64>| Operating { duty: cal.duty(rpm), rpm, power, current: None };
            let (fb, pb) = (op(k.fan, &fcal, None), op(k.pump, &pcal, k.pump_power));
            actual.epoch.push(k.epoch);
            actual.fan_duty.push(fb.duty);
            actual.pump_duty.push(pb.duty);
            let old_model = OldCorrected { inner: &feeder.model, corr: &old };
            let new_model = Corrected::planner(&feeder.model, &new);
            for v in vars.iter_mut() {
                let zero_ok = cc.fan_may_stop(k.water, v.stopped);
                let fan = Axis { name: "fan", cfg: &fc, cal: &fcal, free: true, base: fb, zero_ok };
                let pump = Axis { name: "pump", cfg: &pc, cal: &pcal, free: true, base: pb, zero_ok: false };
                let m: &dyn Model = match v.name {
                    "raw" => &feeder.model,
                    "live" => &old_model,
                    _ => &new_model,
                };
                let Ok(p) = planner.plan(m, &fan, &pump, &temps, v.prev) else { continue };
                let (fd, pd) = (fan.fit(p.fan_rpm).0, pump.fit(p.pump_rpm).0);
                v.prev = Some((p.fan_rpm, p.pump_rpm));
                v.stopped = fd == 0.0;
                v.out.epoch.push(k.epoch);
                v.out.fan_duty.push(fd);
                v.out.pump_duty.push(pd);
                v.out.water.push(p.water.unwrap_or(f64::NAN));
                v.out.feasible.push(p.feasible);
            }
        }
        new.feed(k.epoch, k.ok, k.water, k.ctl, &k.live);
        old.feed(k.epoch, k.ok, k.water, k.ctl, &k.live);
    }
    let _ = std::fs::remove_dir_all(&dir);
    let floor = fc.floor_duty;
    for hh in [60, 120] {
        let (o, n) = (old.state().get(&hh), new.state().get(&hh));
        println!("F2 final state h {hh}: live bias {:?} scale {:?} n {:?} | new bias {:?} scale {:?} kappa {:?} n {:?}", o.map(|r| r.theta[0]), o.map(|r| 1.0 + r.theta[1]), o.map(|r| r.n), n.map(|r| r.theta[0]), n.map(|r| 1.0 + r.theta[1]), n.map(|r| r.kappa(&cfg)), n.map(|r| r.n));
    }
    println!("F2 fan floor duty {floor}");
    println!("F2 target {target} water_limit {} plans every {every} s from {from} to {to}, samples {}", cc.water_limit, actual.epoch.len());
    println!("F2 actual history (firmware PID, duty derived from rpm): fan median {:.1} p90 {:.1} pump median {:.1} p90 {:.1}", pct(&actual.fan_duty, 0.5), pct(&actual.fan_duty, 0.9), pct(&actual.pump_duty, 0.5), pct(&actual.pump_duty, 0.9));
    for v in &vars {
        let o = &v.out;
        let margin: Vec<f64> = o.water.iter().map(|w| target - w).collect();
        let infeasible = o.feasible.iter().filter(|f| !**f).count();
        let fm: Vec<f64> = margin.iter().zip(&o.feasible).filter(|(_, f)| **f).map(|(m, _)| *m).collect();
        println!("F2 {}: n {} fan duty median {:.1} p90 {:.1} floor share {:.3} changes>=1 {} >=5 {} | pump duty median {:.1} p90 {:.1} changes>=1 {} | margin to target p10 {:.3} median {:.3} p90 {:.3} min {:.3} | feasible-only margin p10 {:.3} median {:.3} | plans above target {} above water_limit {} infeasible {infeasible}", v.name, o.epoch.len(), pct(&o.fan_duty, 0.5), pct(&o.fan_duty, 0.9), share(&o.fan_duty, |d| d <= floor + 0.5), changes(&o.fan_duty, 1.0), changes(&o.fan_duty, 5.0), pct(&o.pump_duty, 0.5), pct(&o.pump_duty, 0.9), changes(&o.pump_duty, 1.0), pct(&margin, 0.1), pct(&margin, 0.5), pct(&margin, 0.9), pct(&margin, 0.0), pct(&fm, 0.1), pct(&fm, 0.5), o.water.iter().filter(|w| **w > target).count(), o.water.iter().filter(|w| **w > cc.water_limit).count());
    }
    let (l, n) = (&vars[1].out, &vars[2].out);
    let same: Vec<usize> = (0..l.epoch.len().min(n.epoch.len())).filter(|i| l.epoch[*i] == n.epoch[*i]).collect();
    let diff: Vec<f64> = same.iter().map(|i| n.fan_duty[*i] - l.fan_duty[*i]).collect();
    let pdiff: Vec<f64> = same.iter().map(|i| n.pump_duty[*i] - l.pump_duty[*i]).collect();
    let mdiff: Vec<f64> = same.iter().map(|i| (target - n.water[*i]) - (target - l.water[*i])).collect();
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    println!("F2 new minus live per plan: fan duty median {:.2} p10 {:.2} p90 {:.2} mean {:.3} share lower {:.3} higher {:.3}; pump duty median {:.2} mean {:.3}; predicted margin median {:.3} p10 {:.3} mean {:.3}", pct(&diff, 0.5), pct(&diff, 0.1), pct(&diff, 0.9), mean(&diff), share(&diff, |d| d < -0.5), share(&diff, |d| d > 0.5), pct(&pdiff, 0.5), mean(&pdiff), pct(&mdiff, 0.5), pct(&mdiff, 0.1), mean(&mdiff));
    let mut days = std::collections::BTreeMap::<i64, Vec<f64>>::new();
    for (j, i) in same.iter().enumerate() {
        days.entry((l.epoch[*i] - from) / 86400).or_default().push(diff[j]);
    }
    println!("F2 new minus live fan duty mean by day {:?}", days.iter().map(|(d, v)| (*d, (mean(v) * 100.0).round() / 100.0)).collect::<Vec<_>>());
}

const PLANT_BLOCK_S: usize = 3600;
const PLANT_WARM_S: usize = 300;
const PLANT_GATE_K: f64 = 0.5;
const ETA_CPU: f64 = 0.96;
const SETTLE: [f64; 4] = [0.05, 50.0, 0.015, 10.0];

struct Cols {
    water: usize,
    fan: usize,
    pump: usize,
    pump_power: usize,
    cpu: usize,
    gpu: usize,
    phase: usize,
}

impl Cols {
    fn of(h: &History) -> Cols {
        let c = |n: &str| h.col(n);
        Cols { water: c("d5next/water/temp"), fan: c("d5next/fan/rpm"), pump: c("d5next/pump/rpm"), pump_power: c("d5next/pump/power"), cpu: c("/intelcpu/0/power/0"), gpu: c("nvml/0/power"), phase: c("daisyloop/step/phase") }
    }
    fn live(&self, r: &[f32]) -> bool {
        [self.water, self.fan, self.pump, self.pump_power, self.cpu, self.gpu].iter().all(|i| r[*i].is_finite()) && !r[self.phase].is_finite()
    }
    fn watts(&self, r: &[f32], pump_power: f64) -> f64 {
        ETA_CPU * (r[self.cpu] as f64).max(0.0) + (r[self.gpu] as f64).max(0.0) + pump_power
    }
}

struct PlantFit {
    global: f64,
    by_block: Vec<f64>,
    rmse_global: f64,
    rmse_day: f64,
    rmse_block: f64,
    rmse_previous_block: f64,
    blocks: usize,
}

impl PlantFit {
    const GRID: (f64, f64, f64) = (5.0, 35.0, 0.5);

    fn blocks(h: &History, c: &Cols) -> Vec<(i64, usize)> {
        let mut out = Vec::new();
        let mut t = 0;
        while t + PLANT_BLOCK_S <= h.rows {
            if (t..t + PLANT_BLOCK_S).all(|i| c.live(h.row(i))) {
                out.push(((h.k0 + t as i64) / 86400, t));
            }
            t += PLANT_BLOCK_S;
        }
        out
    }

    fn sse(h: &History, c: &Cols, t0: usize, ambient: f64) -> (f64, usize) {
        let mut p = Plant::new(PlantSpec { ambient, ..PlantSpec::MEASURED });
        p.retarget(h.row(t0)[c.water] as f64);
        let (mut sse, mut n) = (0.0, 0);
        for i in 0..PLANT_BLOCK_S {
            let r = h.row(t0 + i);
            let got = p.step(c.watts(r, r[c.pump_power] as f64), r[c.fan] as f64);
            if i >= PLANT_WARM_S {
                sse += (got - r[c.water] as f64).powi(2);
                n += 1;
            }
        }
        (sse, n)
    }

    fn grid() -> Vec<f64> {
        let (lo, hi, st) = Self::GRID;
        (0..=((hi - lo) / st) as usize).map(|i| lo + st * i as f64).collect()
    }

    fn rmse(h: &History, c: &Cols, blocks: &[&(i64, usize)], amb: impl Fn(&(i64, usize)) -> f64) -> f64 {
        let (s, n) = blocks.iter().fold((0.0, 0), |acc, b| {
            let (s, n) = Self::sse(h, c, b.1, amb(b));
            (acc.0 + s, acc.1 + n)
        });
        (s / n.max(1) as f64).sqrt()
    }

    fn best(h: &History, c: &Cols, blocks: &[&(i64, usize)]) -> f64 {
        Self::grid().into_iter().map(|a| (a, Self::rmse(h, c, blocks, |_| a))).min_by(|a, b| a.1.total_cmp(&b.1)).unwrap().0
    }

    fn run(h: &History, c: &Cols) -> PlantFit {
        let blocks = Self::blocks(h, c);
        let all: Vec<&(i64, usize)> = blocks.iter().collect();
        let global = Self::best(h, c, &all);
        let days: std::collections::BTreeSet<i64> = blocks.iter().map(|b| b.0).collect();
        let per_day: std::collections::BTreeMap<i64, f64> = days.iter().map(|d| (*d, Self::best(h, c, &blocks.iter().filter(|b| b.0 == *d).collect::<Vec<_>>()))).collect();
        let mine: Vec<f64> = blocks.iter().map(|b| Self::best(h, c, &[b])).collect();
        let by: std::collections::HashMap<usize, f64> = blocks.iter().zip(&mine).map(|(b, a)| (b.1, *a)).collect();
        let (mut s, mut n) = (0.0, 0);
        for b in blocks.iter().filter(|b| b.1 >= PLANT_BLOCK_S && by.contains_key(&(b.1 - PLANT_BLOCK_S))) {
            let (x, k) = Self::sse(h, c, b.1, by[&(b.1 - PLANT_BLOCK_S)]);
            (s, n) = (s + x, n + k);
        }
        let nb = h.rows / PLANT_BLOCK_S + 1;
        let mut by_block = vec![f64::NAN; nb];
        for (b, a) in blocks.iter().zip(&mine) {
            by_block[b.1 / PLANT_BLOCK_S] = *a;
        }
        let mut last = global;
        for v in by_block.iter_mut() {
            if v.is_nan() { *v = last } else { last = *v }
        }
        PlantFit { global, rmse_global: Self::rmse(h, c, &all, |_| global), rmse_day: Self::rmse(h, c, &all, |b| per_day[&b.0]), rmse_block: Self::rmse(h, c, &all, |b| by[&b.1]), rmse_previous_block: (s / n.max(1) as f64).sqrt(), blocks: blocks.len(), by_block }
    }

    fn ambient(&self, t: usize) -> f64 {
        self.by_block[(t / PLANT_BLOCK_S).min(self.by_block.len() - 1)]
    }

    fn passes(&self) -> bool {
        self.rmse_global <= PLANT_GATE_K || self.rmse_previous_block <= PLANT_GATE_K
    }

    fn json(&self) -> serde_json::Value {
        serde_json::json!({"block_s": PLANT_BLOCK_S, "warm_s": PLANT_WARM_S, "gate_k": PLANT_GATE_K, "blocks": self.blocks, "ambient_global": self.global, "rmse_constant_ambient": self.rmse_global, "rmse_per_day_ambient": self.rmse_day, "rmse_per_hour_ambient": self.rmse_block, "rmse_ambient_carried_from_previous_hour": self.rmse_previous_block, "gate_applies_to": "constant ambient or ambient carried from the previous hour (per-day and per-hour ambient are in-sample and informational)", "pass": self.passes()})
    }
}

#[test]
#[ignore]
fn f_plant_reproduces_the_logged_water_from_the_logged_actuators() {
    let h = History::load(&std::env::var("DL_HIST").expect("DL_HIST")).filled(30);
    let c = Cols::of(&h);
    let fit = PlantFit::run(&h, &c);
    println!("F3 plant {}", fit.json());
    if let Ok(out) = std::env::var("DL_PLANT_OUT") {
        std::fs::write(out, serde_json::to_string_pretty(&fit.json()).unwrap()).unwrap();
    }
}

struct Settle {
    level: f64,
    anchor: f64,
    anchor_t: i64,
    done: bool,
    last: i64,
    init: bool,
}

impl Settle {
    fn new() -> Settle {
        Settle { level: 0.0, anchor: 0.0, anchor_t: 0, done: false, last: 0, init: false }
    }
    fn push(&mut self, t: i64, v: f64) -> bool {
        let [thr, start, band, stable_s] = SETTLE;
        if !self.init || t - self.last > 3 {
            (self.level, self.anchor, self.anchor_t, self.done, self.last, self.init) = (v, v, t, false, t, true);
            return false;
        }
        self.last = t;
        if (v - self.anchor).abs() > band * self.anchor.max(start) {
            (self.anchor, self.anchor_t, self.done) = (v, t, false);
            return false;
        }
        if self.done || ((t - self.anchor_t) as f64) < stable_s {
            return false;
        }
        self.done = true;
        let hit = (self.anchor - self.level).abs() >= thr * self.level.max(start);
        if hit {
            self.level = self.anchor;
        }
        hit
    }
}

#[test]
fn settle_counts_match_the_shared_fixture() {
    let fx: serde_json::Value = serde_json::from_str(include_str!("../models/fixtures/settle_series.json")).unwrap();
    let cfg = &fx["cfg"];
    assert_eq!([cfg["threshold"].as_f64().unwrap(), cfg["start_min"].as_f64().unwrap(), cfg["band"].as_f64().unwrap(), cfg["stable_s"].as_f64().unwrap()], SETTLE);
    for case in fx["cases"].as_array().unwrap() {
        let mut s = Settle::new();
        let n: u64 = case["rpm"].as_array().unwrap().iter().enumerate().map(|(i, v)| s.push(i as i64, v.as_f64().unwrap()) as u64).sum();
        assert_eq!(n, case["expected"].as_u64().unwrap(), "{}", case["name"]);
    }
}

struct Act {
    cfg: ChannelConfig,
    cal: Calibration,
    min: Calibration,
    goal: f64,
    out: f64,
    cmd: f64,
}

impl Act {
    const QUANTUM_REF_S: f64 = 30.0;
    fn new(kind: ControlKind) -> Act {
        let cfg = ChannelConfig::defaults(kind);
        Act { cal: cfg.calibration(), min: cfg.min_calibration(), cfg, goal: 0.0, out: 0.0, cmd: 0.0 }
    }
    fn reset(&mut self, rpm: f64) {
        let d = self.cfg.commandable(self.cal.duty(rpm), rpm < 1.0);
        (self.goal, self.out, self.cmd) = (d, d, d);
    }
    fn rpm(&self) -> f64 {
        self.cal.rpm(self.cmd)
    }
    fn bound(&self, water: f64, fan_start: Option<f64>) -> f64 {
        let raw = if fan_start.is_some_and(|s| water < s) { 0.0 } else { self.min.at(water) };
        if raw <= 0.0 { 0.0 } else { self.cfg.commandable(raw, false) }
    }
    fn retarget(&mut self, want_rpm: f64, bound: f64, zero_ok: bool) -> Option<f64> {
        let (lo, hi) = (self.cal.rpm(self.cfg.floor_duty), self.cal.rpm(self.cfg.max_duty));
        let goal = self.cfg.commandable(self.cal.duty(want_rpm.clamp(lo, hi).max(self.cal.rpm(bound))), zero_ok);
        if (goal - self.goal).abs() >= self.cfg.deadband_duty.max(f64::EPSILON) {
            let old = self.goal;
            self.goal = goal;
            return Some(old);
        }
        None
    }
    fn slew(&mut self, bound: f64) {
        let tgt = self.goal.max(bound);
        let (from, want) = (self.cal.rpm(self.out), self.cal.rpm(tgt));
        let new = if want > from { want.min(from + self.cfg.step_up_rpm / Self::QUANTUM_REF_S) } else { want.max(from - self.cfg.step_down_rpm / Self::QUANTUM_REF_S) };
        let mut o = if new == want { tgt } else { self.cal.duty(new) }.max(bound);
        if self.out <= 0.0 && tgt > 0.0 && self.cfg.start_duty > 0.0 {
            o = o.max(self.cfg.start_duty);
        }
        if tgt <= 0.0 && self.cfg.start_duty > 0.0 && o < self.cfg.start_duty {
            o = 0.0;
        }
        let duty = self.cfg.commandable(o, o <= 0.0);
        self.out = duty;
        let diff = (self.cmd - duty).abs();
        let reached = (duty - self.cfg.commandable(tgt, tgt <= 0.0)).abs() < 1e-9;
        if diff >= self.cfg.slew_quantum_duty || reached && diff > 1e-9 {
            self.cmd = duty;
        }
    }
}

#[derive(Default)]
struct DayStat {
    secs: u64,
    fan_settles: u64,
    pump_settles: u64,
    fan_goal5: u64,
    fan_goal1: u64,
    pump_goal5: u64,
    water: Vec<f32>,
    trips46: u64,
    trips48: u64,
    loud: f64,
    rpm: f64,
    max_water: f64,
}

struct Knob {
    name: &'static str,
    dwell: i64,
    switch: f64,
}

struct Twin {
    knob: Knob,
    feeder: Feeder,
    corr: crate::correct::Corrector,
    plant: Plant,
    fan: Act,
    pump: Act,
    sf: Settle,
    sp: Settle,
    prev: Option<(f64, f64)>,
    dwell_until: i64,
    armed: bool,
    reading: f64,
    over: [bool; 2],
    resets: u64,
    pinned_plans: u64,
    escapes: u64,
    plans: u64,
    days: std::collections::BTreeMap<i64, DayStat>,
}

impl Twin {
    fn new(knob: Knob, h: &History, dir: &std::path::Path) -> Twin {
        let models = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("models")];
        let model = crate::model::XgbModel::load(&models, "feature_spec_deploy.json", "model_deploy.json").unwrap();
        let cfg = crate::correct::CorrectionConfig::default();
        let corr = crate::correct::Corrector::new(&cfg, &dir.join(knob.name), model.digest());
        Twin { feeder: Feeder::new(h, model, cfg.restart_hold_secs), corr, plant: Plant::new(PlantSpec::MEASURED), fan: Act::new(ControlKind::Fan), pump: Act::new(ControlKind::Pump), sf: Settle::new(), sp: Settle::new(), prev: None, dwell_until: 0, armed: false, reading: 30.0, over: [false; 2], resets: 0, pinned_plans: 0, escapes: 0, plans: 0, days: Default::default(), knob }
    }

    fn start(&mut self, c: &Cols, r: &[f32], ambient: f64) {
        self.plant = Plant::new(PlantSpec { ambient, ..PlantSpec::MEASURED });
        self.plant.retarget(r[c.water] as f64);
        self.reading = r[c.water] as f64;
        self.fan.reset(r[c.fan] as f64);
        self.pump.reset(r[c.pump] as f64);
        (self.sf, self.sp) = (Settle::new(), Settle::new());
        self.prev = None;
        self.dwell_until = 0;
        self.over = [false; 2];
        self.armed = true;
        self.resets += 1;
    }

    fn plan(&mut self, cc: &crate::control::ControlConfig, k: &Tick, pump_power: f64) {
        use crate::model::{Axis, Operating, Planner, Temps};
        let temps = Temps { water: k.water };
        let (fcfg, pcfg) = (self.fan.cfg.clone(), self.pump.cfg.clone());
        let (fcal, pcal) = (self.fan.cal.clone(), self.pump.cal.clone());
        let stopped = self.fan.cmd <= 0.0;
        let zero_ok = cc.fan_may_stop(k.water, stopped);
        let fb = Operating { duty: self.fan.cmd, rpm: self.fan.rpm(), power: None, current: None };
        let pb = Operating { duty: self.pump.cmd, rpm: self.pump.rpm(), power: Some(pump_power), current: None };
        let held = Operating { duty: self.fan.goal, rpm: self.fan.cal.rpm(self.fan.goal), power: None, current: None };
        let corrected = Corrected::planner(&self.feeder.model, &self.corr);
        let planner = Planner { cfg: cc };
        let run = |pin: bool| {
            let fan = Axis { name: "fan", cfg: &fcfg, cal: &fcal, free: !pin, base: if pin { held } else { fb }, zero_ok };
            let pump = Axis { name: "pump", cfg: &pcfg, cal: &pcal, free: true, base: pb, zero_ok: false };
            planner.plan(&corrected, &fan, &pump, &temps, self.prev).map(|p| (p, fan.fit(p.fan_rpm).1, pump.fit(p.pump_rpm).1))
        };
        let pinned = k.epoch < self.dwell_until;
        let Ok(mut got) = run(pinned) else { return };
        if pinned {
            self.pinned_plans += 1;
            if got.0.water.is_none_or(|w| w > cc.target + cc.plan_hysteresis_k) {
                let Ok(free) = run(false) else { return };
                got = free;
                self.escapes += 1;
            }
        }
        self.plans += 1;
        let (p, fan_rpm, pump_rpm) = got;
        self.prev = Some((p.fan_rpm, p.pump_rpm));
        let w = k.water.unwrap_or(f64::NAN);
        let (bf, bp) = (self.fan.bound(w, Some(cc.fan_start())), self.pump.bound(w, None));
        let day = k.epoch / 86400;
        if let Some(old) = self.fan.retarget(fan_rpm, bf, zero_ok) {
            let step = (self.fan.goal - old).abs();
            let d = self.days.entry(day).or_default();
            d.fan_goal1 += (step >= 1.0) as u64;
            d.fan_goal5 += (if old > 0.0 { step / old >= SETTLE[0] } else { self.fan.goal > 0.0 }) as u64;
            if self.knob.dwell > 0 {
                self.dwell_until = k.epoch + self.knob.dwell;
            }
        }
        if let Some(old) = self.pump.retarget(pump_rpm, bp, false) {
            self.days.entry(day).or_default().pump_goal5 += (if old > 0.0 { (self.pump.goal - old).abs() / old >= SETTLE[0] } else { true }) as u64;
        }
    }

    fn tick(&mut self, cc: &crate::control::ControlConfig, h: &History, c: &Cols, t: usize, every: i64, fit: &PlantFit) {
        let row = h.row(t);
        let epoch = h.k0 + t as i64;
        if !c.live(row) {
            self.armed = false;
            return;
        }
        let day = epoch / 86400;
        if !self.armed {
            self.start(c, row, fit.ambient(t));
        }
        let logged_pump = row[c.pump] as f64;
        let pump_power = row[c.pump_power] as f64 * if logged_pump > 100.0 { (self.pump.rpm() / logged_pump).powi(3) } else { 1.0 };
        let mut r = row.to_vec();
        (r[c.water], r[c.fan], r[c.pump], r[c.pump_power]) = (self.reading as f32, self.fan.rpm() as f32, self.pump.rpm() as f32, pump_power as f32);
        let Some(k) = self.feeder.step_row(h, &r, t) else { return };
        if epoch % every == 0 && k.ok && !k.live.is_empty() && self.feeder.model.ready() {
            self.plan(cc, &k, pump_power);
        }
        self.corr.feed(k.epoch, k.ok, k.water, k.ctl, &k.live);
        let w = self.reading;
        let (bf, bp) = (self.fan.bound(w, Some(cc.fan_start())), self.pump.bound(w, None));
        self.fan.slew(bf);
        self.pump.slew(bp);
        let d = self.days.entry(day).or_default();
        d.secs += 1;
        d.fan_settles += self.sf.push(epoch, self.fan.rpm()) as u64;
        d.pump_settles += self.sp.push(epoch, self.pump.rpm()) as u64;
        d.loud += (self.fan.rpm() / 1460.0).powi(5);
        d.rpm += self.fan.rpm();
        if epoch % 10 == 0 {
            d.water.push(w as f32);
        }
        d.max_water = d.max_water.max(w);
        for (i, lim) in [46.0, 48.0].iter().enumerate() {
            let now = w > *lim;
            if now && !self.over[i] {
                if i == 0 { d.trips46 += 1 } else { d.trips48 += 1 }
            }
            self.over[i] = now;
        }
        self.plant.spec.ambient = fit.ambient(t);
        self.reading = self.plant.step(c.watts(row, pump_power), self.fan.rpm());
    }
}

struct Boot {
    seed: u64,
}

impl Boot {
    fn next(&mut self) -> u64 {
        self.seed = self.seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.seed >> 33
    }
    fn reduction(&mut self, base: &[(f64, f64)], var: &[(f64, f64)], draws: usize) -> [f64; 3] {
        let n = base.len();
        let point = |idx: &dyn Fn(usize) -> usize| {
            let (b, v): (f64, f64) = (0..n).fold((0.0, 0.0), |a, i| (a.0 + base[idx(i)].0, a.1 + var[idx(i)].0));
            1.0 - v / b.max(1e-9)
        };
        let est = point(&|i| i);
        let mut xs: Vec<f64> = (0..draws).map(|_| {
            let pick: Vec<usize> = (0..n).map(|_| self.next() as usize % n).collect();
            point(&|i| pick[i])
        }).collect();
        xs.sort_by(|a, b| a.total_cmp(b));
        [est, xs[(draws as f64 * 0.025) as usize], xs[((draws as f64 * 0.975) as usize).min(draws - 1)]]
    }
}

#[test]
#[ignore]
fn f_closed_loop_fan_dwell_and_switching_cost_over_the_real_power_history() {
    use crate::control::ControlConfig;
    let h = History::load(&std::env::var("DL_HIST").expect("DL_HIST")).filled(30);
    let c = Cols::of(&h);
    let env = |k: &str, d: i64| std::env::var(k).ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(d);
    let (from, to, every) = (env("DL_FROM", h.k0), env("DL_TO", h.k0 + h.rows as i64), env("DL_PLAN", 30));
    let min_day_s = env("DL_MIN_DAY_S", 3600) as u64;
    let target = std::env::var("DL_TARGET").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(34.0);
    let fit = PlantFit::run(&h, &c);
    println!("F3 plant {}", fit.json());
    let mut out = serde_json::json!({"plant": fit.json(), "plan_every_s": every, "target": target, "fan_start": ControlConfig::default().fan_start()});
    let write = |out: &serde_json::Value| {
        if let Ok(path) = std::env::var("DL_OUT") {
            std::fs::write(path, serde_json::to_string_pretty(out).unwrap()).unwrap();
        }
    };
    if !fit.passes() {
        out["verdict"] = "blocked".into();
        println!("F3 BLOCKED: plant does not reproduce the logged water within {PLANT_GATE_K} K");
        if std::env::var("DL_EXPLORE").is_err() {
            write(&out);
            return;
        }
        out["exploratory"] = true.into();
    }
    let all = [("cur", 0, 0.0), ("d60", 60, 0.0), ("d120", 120, 0.0), ("sw10", 0, 0.1), ("sw30", 0, 0.3), ("d60sw10", 60, 0.1)];
    let only = std::env::var("DL_VARIANTS").ok();
    let knobs: Vec<Knob> = all.iter().filter(|k| only.as_ref().is_none_or(|o| o.split(',').any(|x| x == k.0))).map(|k| Knob { name: k.0, dwell: k.1, switch: k.2 }).collect();
    let dir = std::env::temp_dir().join(format!("daisyloop-dwell-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut twins: Vec<(Twin, ControlConfig)> = knobs.into_iter().map(|k| {
        let mut cc = ControlConfig::default();
        cc.water_target = Some(target);
        cc.target = target;
        cc.switch_cost = k.switch;
        (Twin::new(k, &h, &dir), cc)
    }).collect();
    let start = std::time::Instant::now();
    for t in (from - h.k0).max(0) as usize..h.rows {
        if h.k0 + t as i64 >= to {
            break;
        }
        for (tw, cc) in twins.iter_mut() {
            tw.tick(cc, &h, &c, t, every, &fit);
        }
        if t % 20000 == 0 && std::env::var("DL_PROGRESS").is_ok() {
            println!("F3 progress t {t} of {} after {:.0} s", h.rows, start.elapsed().as_secs_f64());
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    let logged = {
        let (mut s, mut days) = (Settle::new(), std::collections::BTreeMap::<i64, (u64, u64)>::new());
        for t in (from - h.k0).max(0) as usize..h.rows.min((to - h.k0).max(0) as usize) {
            let r = h.row(t);
            if c.live(r) {
                let e = days.entry((h.k0 + t as i64) / 86400).or_default();
                e.0 += 1;
                e.1 += s.push(h.k0 + t as i64, r[c.fan] as f64) as u64;
            } else {
                s = Settle::new();
            }
        }
        days
    };
    let keep: Vec<i64> = logged.iter().filter(|(d, v)| v.0 >= min_day_s && twins.iter().all(|(tw, _)| tw.days.get(d).is_some_and(|x| x.secs >= min_day_s))).map(|(d, _)| *d).collect();
    let mut boot = Boot { seed: 0 };
    let rows = |tw: &Twin, f: &dyn Fn(&DayStat) -> f64| -> Vec<(f64, f64)> { keep.iter().map(|d| (f(&tw.days[d]), tw.days[d].secs as f64 / 3600.0)).collect() };
    let pool = |tw: &Twin, f: &dyn Fn(&DayStat) -> f64| -> f64 {
        let r = rows(tw, f);
        r.iter().map(|x| x.0).sum::<f64>() / r.iter().map(|x| x.1).sum::<f64>().max(1e-9)
    };
    let p95 = |tw: &Twin| -> f64 {
        let v: Vec<f64> = keep.iter().flat_map(|d| tw.days[d].water.iter().map(|x| *x as f64)).collect();
        pct(&v, 0.95)
    };
    let hours: f64 = keep.iter().map(|d| logged[d].0 as f64 / 3600.0).sum();
    out["days"] = keep.iter().map(|d| *d).collect::<Vec<_>>().into();
    out["hours"] = hours.into();
    out["logged_firmware_fan_settles_per_h"] = (keep.iter().map(|d| logged[d].1 as f64).sum::<f64>() / hours).into();
    let base = twins.iter().find(|(tw, _)| tw.knob.name == "cur");
    let mut variants = serde_json::Map::new();
    for (tw, _) in &twins {
        let settles = rows(tw, &|d| d.fan_settles as f64);
        let goals = rows(tw, &|d| d.fan_goal5 as f64);
        let mut v = serde_json::json!({
            "fan_settles_per_h": pool(tw, &|d| d.fan_settles as f64),
            "fan_goal_changes5_per_h": pool(tw, &|d| d.fan_goal5 as f64),
            "fan_goal_changes1_per_h": pool(tw, &|d| d.fan_goal1 as f64),
            "pump_settles_per_h": pool(tw, &|d| d.pump_settles as f64),
            "pump_goal_changes5_per_h": pool(tw, &|d| d.pump_goal5 as f64),
            "water_p95": p95(tw),
            "water_max": keep.iter().map(|d| tw.days[d].max_water).fold(f64::NAN, f64::max),
            "trips_above_46": keep.iter().map(|d| tw.days[d].trips46).sum::<u64>(),
            "trips_above_48": keep.iter().map(|d| tw.days[d].trips48).sum::<u64>(),
            "mean_fan_rpm": keep.iter().map(|d| tw.days[d].rpm).sum::<f64>() / (hours * 3600.0),
            "loudness_proxy_mean_rpm5": keep.iter().map(|d| tw.days[d].loud).sum::<f64>() / (hours * 3600.0),
            "plans": tw.plans, "pinned_plans": tw.pinned_plans, "escapes": tw.escapes, "resets": tw.resets,
            "per_day_fan_settles": keep.iter().map(|d| (d.to_string(), tw.days[d].fan_settles)).collect::<std::collections::BTreeMap<_, _>>(),
            "per_day_water_p95": keep.iter().map(|d| (d.to_string(), pct(&tw.days[d].water.iter().map(|x| *x as f64).collect::<Vec<_>>(), 0.95))).collect::<std::collections::BTreeMap<_, _>>(),
        });
        if let Some((b, _)) = base {
            if b.knob.name != tw.knob.name {
                v["settles_reduction_vs_cur"] = boot.reduction(&rows(b, &|d| d.fan_settles as f64), &settles, 4000).to_vec().into();
                v["goal_changes_reduction_vs_cur"] = boot.reduction(&rows(b, &|d| d.fan_goal5 as f64), &goals, 4000).to_vec().into();
                v["p95_delta_vs_cur"] = (p95(tw) - p95(b)).into();
            }
        }
        println!("F3 {} {}", tw.knob.name, serde_json::to_string(&v).unwrap().chars().take(900).collect::<String>());
        variants.insert(tw.knob.name.to_string(), v);
    }
    out["variants"] = variants.into();
    write(&out);
}
