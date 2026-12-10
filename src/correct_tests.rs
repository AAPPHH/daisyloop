use super::*;

const REST: [f64; 3] = [800.0, 3000.0, 150.0];
const HORIZONS: [u32; 4] = [30, 60, 90, 120];

fn water(t: i64) -> f64 {
    32.0 + 2.0 * (t as f64 / 300.0).sin() + 0.5 * (t as f64 / 47.0).sin()
}

fn response(t: i64) -> f64 {
    1.5 + (t as f64 / 500.0).sin()
}

struct Truth {
    bias: f64,
    scale: f64,
}

impl Truth {
    fn live(&self, t: i64) -> Vec<Live> {
        HORIZONS.iter().map(|h| Live { h: *h, pred: water(t + *h as i64) - water(t) - self.bias - self.scale * response(t), response: response(t) }).collect()
    }
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("daisyloop-corr-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(c: &mut Corrector, truth: &Truth, from: i64, to: i64) {
    for t in from..to {
        c.feed(t, true, Some(water(t)), REST, &truth.live(t));
    }
}

fn cfg() -> CorrectionConfig {
    CorrectionConfig::default()
}

#[test]
fn rls_recovers_a_constant_bias_and_a_response_scale_error() {
    let d = dir("recover");
    let mut c = Corrector::new(&cfg(), &d, 1);
    run(&mut c, &Truth { bias: 0.3, scale: 0.2 }, 0, 6 * 3600);
    for h in HORIZONS {
        let r = c.state()[&h];
        assert!((r.theta[0] - 0.3).abs() < 0.08 && (r.theta[1] - 0.2).abs() < 0.06, "{h} {r:?}");
    }
    let shown = c.shown();
    assert!(shown.iter().all(|s| s.acting && (s.scale - 1.2).abs() < 0.06 && (s.bias - 0.3).abs() < 0.08));
    assert!((c.delta(120, 2.0) - (0.3 + 0.2 * 2.0)).abs() < 0.05);
}

#[test]
fn the_correction_acts_only_after_the_minimum_number_of_updates() {
    let d = dir("min");
    let mut c = Corrector::new(&cfg(), &d, 1);
    let truth = Truth { bias: 0.4, scale: 0.0 };
    run(&mut c, &truth, 0, 600);
    assert!(c.state()[&120].n < cfg().min_updates && c.delta(120, 1.0) == 0.0 && c.shown().iter().all(|s| !s.acting && s.delta == 0.0));
    run(&mut c, &truth, 600, 4000);
    assert!(c.state()[&120].n >= cfg().min_updates && c.delta(120, 1.0) > 0.2);
    assert_eq!(c.delta(7, 1.0), 0.0);
}

#[test]
fn bias_and_scale_stay_inside_their_bounds_for_any_truth() {
    let d = dir("bounds");
    let c0 = cfg();
    for (bias, scale) in [(3.0, 3.0), (-3.0, -3.0), (0.9, 0.9), (-1.2, 2.0)] {
        let mut c = Corrector::new(&c0, &d, 1);
        for t in 0..4 * 3600 {
            c.feed(t, true, Some(water(t)), REST, &Truth { bias, scale }.live(t));
            for r in c.state().values() {
                assert!(r.bounded(&c0), "{bias} {scale} {r:?}");
            }
        }
        assert!(c.shown().iter().all(|s| s.bias.abs() <= 1.0 && (0.5..=1.5).contains(&s.scale)));
    }
}

#[test]
fn skipped_seconds_never_update() {
    let d = dir("skip");
    let truth = Truth { bias: 0.5, scale: 0.0 };
    let n = |c: &Corrector| c.state().get(&120).map_or(0, |r| r.n);
    let mut c = Corrector::new(&cfg(), &d, 1);
    for t in 0..3000 {
        c.feed(t, false, Some(water(t)), REST, &truth.live(t));
    }
    assert_eq!(n(&c), 0);
    for t in 3000..6000 {
        c.feed(t, true, None, REST, &truth.live(t));
    }
    assert_eq!(n(&c), 0);
    for t in 6000..9000 {
        c.feed(t, true, Some(water(t)), REST, &[]);
    }
    assert_eq!(n(&c), 0);
    for t in 9000..12000 {
        c.feed(t, true, Some(31.0), REST, &truth.live(t));
    }
    assert_eq!(n(&c), 0);
    for t in 12000..12400 {
        c.feed(t, true, Some(water(t)), REST, &truth.live(t));
    }
    assert!(n(&c) > 0);
    let before = n(&c);
    c.feed(12400, false, Some(water(12400)), REST, &truth.live(12400));
    for t in 12401..12520 {
        c.feed(t, true, Some(water(t)), REST, &truth.live(t));
        assert_eq!(n(&c), before, "{t}");
    }
    c.feed(12600, true, Some(water(12600)), REST, &truth.live(12600));
    assert_eq!(n(&c), before);
    c.feed(12601, true, Some(water(12601) + 5.0), REST, &truth.live(12601));
    assert_eq!(n(&c), before);
}

#[test]
fn an_outlier_residual_is_rejected_and_counted() {
    let d = dir("outlier");
    let truth = Truth { bias: 0.2, scale: 0.0 };
    let mut c = Corrector::new(&cfg(), &d, 1);
    run(&mut c, &truth, 0, 2000);
    let wild = Truth { bias: 6.0, scale: 0.0 };
    run(&mut c, &wild, 2000, 2062);
    let (before, theta) = (c.state()[&60], c.state()[&60].theta);
    run(&mut c, &wild, 2062, 2130);
    let after = c.state()[&60];
    assert!(after.rejected > before.rejected && after.theta == theta && after.n == before.n);
}

#[test]
fn scale_prior_stays_put_without_excitation_and_the_scale_is_not_thrown_by_the_next_one() {
    let d = dir("excite");
    let c0 = cfg();
    let mut c = Corrector::new(&c0, &d, 1);
    let flat = |t: i64| -> Vec<Live> { HORIZONS.iter().map(|h| Live { h: *h, pred: water(t + *h as i64) - water(t) - 0.1, response: 0.0 }).collect() };
    for t in 0..12 * 3600 {
        c.feed(t, true, Some(water(t)), REST, &flat(t));
    }
    let r = c.state()[&120];
    assert!((r.r[2] - r.prior[1]).abs() < 1e-9 * r.prior[1] && (r.theta[0] - 0.1).abs() < 0.02 && r.theta[1].abs() < 1e-9, "{r:?}");
    run(&mut c, &Truth { bias: 0.1, scale: 0.0 }, 12 * 3600, 12 * 3600 + 600);
    assert!(c.state()[&120].theta[1].abs() < 0.1);
}

#[test]
fn state_survives_a_restart_and_is_discarded_for_another_model_or_a_broken_file() {
    let d = dir("persist");
    let c0 = cfg();
    let mut c = Corrector::new(&c0, &d, 0xabc);
    run(&mut c, &Truth { bias: 0.3, scale: 0.1 }, 0, 4000);
    c.save(10_000, false);
    assert!(d.join(Corrector::FILE).exists() && !d.join("online_correction.json.tmp").exists());
    let same = Corrector::new(&c0, &d, 0xabc);
    assert_eq!(same.state().len(), c.state().len());
    for (h, r) in c.state() {
        let s = same.state()[h];
        assert!(s.n == r.n && s.sat == r.sat && s.theta.iter().chain(&s.r).chain(&s.st).zip(r.theta.iter().chain(&r.r).chain(&r.st)).all(|(a, b)| (a - b).abs() <= 1e-12 * (1.0 + b.abs())));
    }
    assert!(same.delta(120, 1.0) > 0.2);
    assert!(Corrector::new(&c0, &d, 0xabd).state().is_empty());
    assert!(Corrector::new(&c0, &d, 0).state().is_empty());
    std::fs::write(d.join(Corrector::FILE), "{ not json").unwrap();
    assert!(Corrector::new(&c0, &d, 0xabc).state().is_empty());
    let bad = Saved { version: Corrector::VERSION, digest: format!("{:016x}", 0xabcu64), horizons: BTreeMap::from([(120, Rls { theta: [9.0, 0.0], ..Rls::fresh(&c0, 120) })]) };
    std::fs::write(d.join(Corrector::FILE), serde_json::to_string(&Saved { version: 1, digest: format!("{:016x}", 0xabcu64), horizons: BTreeMap::from([(120, Rls::fresh(&c0, 120))]) }).unwrap()).unwrap();
    assert!(Corrector::new(&c0, &d, 0xabc).state().is_empty());
    std::fs::write(d.join(Corrector::FILE), serde_json::to_string(&bad).unwrap()).unwrap();
    assert!(Corrector::new(&c0, &d, 0xabc).state().is_empty());
    let off = CorrectionConfig { enabled: false, ..c0 };
    let mut c = Corrector::new(&off, &d, 1);
    run(&mut c, &Truth { bias: 0.3, scale: 0.1 }, 0, 4000);
    assert!(c.state().is_empty() && c.delta(120, 1.0) == 0.0);
}

#[test]
fn saving_is_throttled_and_only_when_something_changed() {
    let d = dir("throttle");
    let mut c = Corrector::new(&cfg(), &d, 7);
    c.save(0, true);
    assert!(!d.join(Corrector::FILE).exists());
    run(&mut c, &Truth { bias: 0.3, scale: 0.1 }, 0, 400);
    c.save(1000, false);
    let first = std::fs::read_to_string(d.join(Corrector::FILE)).unwrap();
    run(&mut c, &Truth { bias: 0.3, scale: 0.1 }, 400, 800);
    c.save(1010, false);
    assert_eq!(std::fs::read_to_string(d.join(Corrector::FILE)).unwrap(), first);
    c.save(1010, true);
    assert_ne!(std::fs::read_to_string(d.join(Corrector::FILE)).unwrap(), first);
}

#[test]
fn the_config_validates_and_rejects_nonsense() {
    assert!(cfg().validate().is_ok());
    for bad in ["half_life_secs = 0.0", "half_life_secs = 100.0", "update_secs = 0", "bias_max = -1.0", "scale_min = 1.2", "scale_max = 0.9", "restart_hold_secs = -1", "jump_k = 0.0"] {
        assert!(toml::from_str::<CorrectionConfig>(bad).unwrap().validate().is_err(), "{bad}");
    }
    assert!(toml::from_str::<CorrectionConfig>("half_life_secs = 7200.0\nenabled = false").unwrap().validate().is_ok());
    assert!((cfg().lambda().powf(2160.0) - 0.5).abs() < 1e-9);
}

#[test]
fn only_windows_with_held_fan_and_pump_rpm_update() {
    let d = dir("held");
    let truth = Truth { bias: 0.4, scale: 0.0 };
    let mut c = Corrector::new(&cfg(), &d, 1);
    for t in 0..4000 {
        c.feed(t, true, Some(water(t)), [800.0 + 400.0 * ((t / 20) % 2) as f64, 3000.0, 150.0], &truth.live(t));
    }
    assert_eq!(c.state().get(&120).map_or(0, |r| r.n), 0);
    for t in 4000..8000 {
        c.feed(t, true, Some(water(t)), [800.0 + 10.0 * ((t / 20) % 2) as f64, 3000.0 + 30.0 * ((t / 7) % 2) as f64, 150.0], &truth.live(t));
    }
    assert!(c.state()[&120].n > 100);
    for t in 8000..8200 {
        c.feed(t, true, Some(water(t)), [800.0, 3000.0, 150.0 + 100.0 * ((t / 30) % 2) as f64], &truth.live(t));
    }
    let n = c.state()[&120].n;
    for t in 8200..12000 {
        c.feed(t, true, Some(water(t)), [800.0, 3000.0, 150.0 + 100.0 * ((t / 30) % 2) as f64], &truth.live(t));
    }
    assert_eq!(c.state()[&120].n, n);
}

#[test]
fn a_repeated_epoch_keeps_the_latest_values_and_does_not_clear_the_ring_but_a_backwards_jump_does() {
    let truth = Truth { bias: 0.3, scale: 0.1 };
    let n = |c: &Corrector| c.state().get(&120).map_or(0, |r| r.n);
    let (mut clean, mut rep) = (Corrector::new(&cfg(), &dir("rep-a"), 1), Corrector::new(&cfg(), &dir("rep-b"), 1));
    for t in 0..3 * 3600 {
        clean.feed(t, true, Some(water(t)), REST, &truth.live(t));
        rep.feed(t, true, Some(water(t) + if t % 83 == 0 { 0.05 } else { 0.0 }), REST, &truth.live(t));
        if t % 83 == 0 {
            rep.feed(t, true, Some(water(t)), REST, &truth.live(t));
        }
    }
    assert_eq!(n(&rep), n(&clean));
    assert!((0..2).all(|i| (rep.state()[&120].theta[i] - clean.state()[&120].theta[i]).abs() < 0.01));
    let before = n(&rep);
    rep.feed(3 * 3600 - 500, true, Some(water(3 * 3600 - 500)), REST, &truth.live(3 * 3600 - 500));
    for t in 3 * 3600 - 499..3 * 3600 - 400 {
        rep.feed(t, true, Some(water(t)), REST, &truth.live(t));
    }
    assert_eq!(n(&rep), before);
}

#[test]
fn sustained_saturation_raises_the_drift_flag_after_six_hours_and_the_state_stays_bounded() {
    let c0 = cfg();
    let mut c = Corrector::new(&c0, &dir("drift"), 1);
    run(&mut c, &Truth { bias: 3.0, scale: 0.0 }, 0, 5 * 3600);
    let r = c.state()[&120];
    assert!(r.theta[0] > 0.95 * c0.bias_max && r.bounded(&c0));
    assert!(c.drifting().is_empty() && c.shown().iter().all(|s| !s.drift));
    run(&mut c, &Truth { bias: 3.0, scale: 0.0 }, 5 * 3600, 9 * 3600);
    assert!(c.drifting().contains(&120) && c.shown().iter().any(|s| s.drift), "{:?} {:?}", c.state()[&120], c.drifting());
    run(&mut c, &Truth { bias: 0.2, scale: 0.0 }, 9 * 3600, 22 * 3600);
    assert!(c.drifting().is_empty());
    let mut ok = Corrector::new(&c0, &dir("nodrift"), 1);
    run(&mut ok, &Truth { bias: 0.3, scale: 0.1 }, 0, 12 * 3600);
    assert!(ok.drifting().is_empty());
}

#[derive(Deserialize)]
struct Stream {
    config: BTreeMap<String, f64>,
    horizons: BTreeMap<String, Vec<[f64; 15]>>,
}

#[test]
fn the_estimator_matches_the_python_reference_step_by_step() {
    let fx: Stream = serde_json::from_str(include_str!("../models/fixtures/correction_stream.json")).unwrap();
    let c0 = cfg();
    assert!(c0.scale_prior_var == fx.config["sig_p2"] && c0.scale_prior_q == fx.config["q_ref"] && c0.kappa_eps == fx.config["kappa_eps"]);
    let near = |a: f64, b: f64| (a - b).abs() <= 1e-9 * (1.0 + b.abs());
    for (h, rows) in &fx.horizons {
        let h: u32 = h.parse().unwrap();
        let mut r = Rls::fresh(&c0, h);
        assert!(rows.len() > 400);
        for (i, w) in rows.iter().enumerate() {
            r.update(&c0, w[1], w[2], w[3], w[0] as i64);
            let (kappa, alpha) = (r.kappa(&c0), r.st[1] - r.kappa(&c0) * r.st[0]);
            assert!(near(r.theta[0], w[4]) && near(r.theta[1], w[5]) && near(alpha, w[6]) && near(kappa, w[7]) && near(r.r[0], w[8]) && near(r.r[1], w[9]) && near(r.r[2], w[10]) && r.sat as f64 == w[11], "{h} step {i}: {r:?} vs {w:?}");
            if r.n >= c0.min_updates {
                let xh = w[6] + w[7] * w[2];
                assert!(near(r.delta_direct(&c0, w[2]), w[4] + w[5] * xh + (xh - w[2])) && near(r.delta_direct(&c0, w[2]), w[13]), "{h} step {i}");
                assert!(near(r.delta_planner(&c0, w[2] + 1.0, w[2]), w[14]) && near(r.delta_planner(&c0, w[2], w[2]), w[13]), "{h} step {i}");
                assert!(near(r.delta(&c0, w[2]), w[4] + w[5] * w[2]) && near(r.delta(&c0, w[2]), w[12]), "{h} step {i}");
            }
        }
        assert!(r.n >= c0.min_updates && r.theta[1].abs() > 1e-3);
    }
}

fn drive(r: &mut Rls, c: &CorrectionConfig, from: i64, to: i64, resp: impl Fn(i64) -> f64, gain: f64) {
    for k in from..to {
        let t = k * c.update_secs;
        let x = resp(t);
        let noise = 0.03 * (t as f64 / 37.0).sin() + 0.02 * (t as f64 / 91.0).cos();
        r.update(c, noise + (gain - 1.0) * x, x, 1.0, t);
    }
}

#[test]
fn a_nearly_constant_response_does_not_push_the_scale_to_its_floor() {
    let c0 = cfg();
    for h in [60, 90, 120] {
        let mut r = Rls::fresh(&c0, h);
        let scale = h as f64 / 120.0;
        drive(&mut r, &c0, 0, 6 * 3600 * 4 / 10, |t| scale * (-0.54 + 0.05 * (t as f64 / 900.0).sin()), 1.0);
        assert!(r.bounded(&c0) && r.sat == 0 && (r.theta[1]).abs() < 0.2 && r.theta[0].abs() < 0.1, "{h} {r:?}");
    }
}

#[test]
fn a_real_gain_change_is_tracked_within_a_day_and_a_cold_start_in_quiet_data_is_fine() {
    let c0 = cfg();
    let loud = |t: i64| 1.0 + 0.6 * (t as f64 / 700.0).sin() + 0.3 * (t as f64 / 311.0).sin();
    for (h, gain) in [(60, 0.7), (120, 0.7), (60, 1.3), (120, 1.3)] {
        let mut r = Rls::fresh(&c0, h);
        let sc = h as f64 / 120.0;
        let resp = |t: i64| sc * loud(t);
        drive(&mut r, &c0, 0, 12 * 360, resp, 1.0);
        assert!((1.0 + r.theta[1] - 1.0).abs() < 0.1);
        drive(&mut r, &c0, 12 * 360, 36 * 360, resp, gain);
        assert!((1.0 + r.theta[1] - gain).abs() < 0.1, "{h} {gain} {r:?}");
    }
    let mut r = Rls::fresh(&c0, 120);
    drive(&mut r, &c0, 0, 3 * 360, |t| -0.54 + 0.06 * (t as f64 / 900.0).sin(), 1.0);
    assert!((r.theta[1]).abs() < 0.15 && r.theta[0].abs() < 0.1, "{r:?}");
}

#[test]
fn the_window_mean_fan_ratio_follows_the_ring_and_falls_back_to_one() {
    let truth = Truth { bias: 0.0, scale: 0.0 };
    let c0 = cfg();
    let mut c = Corrector::new(&c0, &dir("ratio"), 1);
    let fan = |t: i64| 800.0 + (t % 100) as f64;
    for t in 0..300 {
        c.feed(t, true, Some(water(t)), [fan(t), 3000.0, 150.0], &truth.live(t));
    }
    let at = c.ring.partition_point(|s| s.epoch < 300 - 1 - 120);
    let old = c.ring[at].epoch;
    let mean = (old..300).map(|t| fan(t).powf(1.2)).sum::<f64>() / (300 - old) as f64;
    assert!((c.ratio(at) - (mean / fan(old).powf(1.2))).abs() < 1e-12);
    let mut n = Corrector::new(&c0, &dir("ratio-nan"), 1);
    for t in 0..300 {
        n.feed(t, true, Some(water(t)), [if t == 250 { f64::NAN } else { 800.0 }, 3000.0, 150.0], &truth.live(t));
    }
    assert_eq!(n.ratio(0), 1.0);
    let mut low = Corrector::new(&c0, &dir("ratio-low"), 1);
    for t in 0..300 {
        low.feed(t, true, Some(water(t)), [40.0, 3000.0, 150.0], &truth.live(t));
    }
    assert_eq!(low.ratio(0), 1.0);
}

struct Linear(f64);

impl Model for Linear {
    fn observe(&mut self, _: &HashMap<String, f64>, _: i64) {}
    fn identified(&self) -> (bool, bool) {
        (true, true)
    }
    fn forecast(&self, hold: &HashMap<String, f64>, _: u32, _: u32) -> Result<Forecast, String> {
        let r = -self.0 * hold.get("fan").copied().unwrap_or(1.0);
        Ok(Forecast { water: 0.5 + r, response: r })
    }
}

#[test]
fn the_planner_sees_exactly_one_plus_s_on_a_candidate_fan_change_and_kappa_only_shapes_the_direct_forecast() {
    let c0 = cfg();
    let mut c = Corrector::new(&c0, &dir("planner"), 1);
    let r = c.horizons.entry(120).or_insert_with(|| Rls::fresh(&c0, 120));
    r.n = c0.min_updates;
    r.theta = [0.1, -0.3];
    r.st = [-1.0, -1.0, 0.01, 0.0];
    let kappa = r.kappa(&c0);
    assert!(kappa < 0.1);
    let m = Linear(1.0);
    let planner = Corrected::planner(&m, &c);
    let direct = Corrected::direct(&m, &c);
    let at = |x: &dyn Model, v: f64| x.forecast(&HashMap::from([("fan".to_string(), v)]), 0, 120).unwrap().water;
    let raw = at(&m, 3.0) - at(&m, 1.0);
    assert!(((at(&planner, 3.0) - at(&planner, 1.0)) / raw - 0.7).abs() < 1e-12);
    let level = direct.forecast(&HashMap::new(), 0, 120).unwrap().water;
    assert!((at(&planner, 1.0) - level).abs() < 1e-12);
    assert!((at(&planner, 2.0) - (level + (at(&m, 2.0) - at(&m, 1.0)) * 0.7)).abs() < 1e-12);
    assert!((level - c.delta_direct(120, -1.0) - at(&m, 1.0)).abs() < 1e-12 && (level - at(&m, 1.0)).abs() > 1e-3);
    assert!(((at(&direct, 3.0) - at(&direct, 1.0)) / raw - 0.7 * kappa).abs() < 1e-12);
    assert_eq!(c.shown()[0].kappa, kappa);
}
