use crate::model::{Forecast, Live, Model};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct CorrectionConfig {
    pub enabled: bool,
    pub half_life_secs: f64,
    pub update_secs: i64,
    pub min_updates: u32,
    pub bias_max: f64,
    pub scale_min: f64,
    pub scale_max: f64,
    pub restart_hold_secs: i64,
    pub hold: [f64; 3],
    pub resid_max: f64,
    pub jump_k: f64,
    pub p0_bias: f64,
    pub scale_prior_var: f64,
    pub scale_prior_q: f64,
    pub scale_prior_h: f64,
    pub fan_exp: f64,
    pub fan_min: f64,
    pub ratio_clip: [f64; 2],
    pub persist_secs: f64,
    pub kappa_eps: f64,
    pub save_secs: i64,
    pub sat_frac: f64,
    pub drift_secs: i64,
}

impl Default for CorrectionConfig {
    fn default() -> Self {
        CorrectionConfig { enabled: true, half_life_secs: 6.0 * 3600.0, update_secs: 10, min_updates: 180, bias_max: 1.0, scale_min: 0.5, scale_max: 1.5, restart_hold_secs: 600, hold: [100.0, 300.0, 80.0], resid_max: 4.0, jump_k: 0.5, p0_bias: 0.25, scale_prior_var: 0.01, scale_prior_q: 2.0, scale_prior_h: 120.0, fan_exp: 1.2, fan_min: 50.0, ratio_clip: [0.5, 2.0], persist_secs: 3600.0, kappa_eps: 0.0005, save_secs: 60, sat_frac: 0.95, drift_secs: 6 * 3600 }
    }
}

impl CorrectionConfig {
    pub fn validate(&self) -> Result<(), String> {
        let nums = [self.hold[0], self.hold[1], self.hold[2], self.half_life_secs, self.bias_max, self.scale_min, self.scale_max, self.resid_max, self.jump_k, self.p0_bias, self.scale_prior_var, self.scale_prior_q, self.scale_prior_h, self.fan_exp, self.fan_min, self.ratio_clip[0], self.ratio_clip[1], self.persist_secs, self.kappa_eps, self.sat_frac];
        if nums.iter().any(|v| !v.is_finite() || *v <= 0.0) || self.update_secs < 1 || self.restart_hold_secs < 0 || self.save_secs < 1 || self.drift_secs < 1 || self.sat_frac > 1.0 || self.ratio_clip[0] > self.ratio_clip[1] {
            return Err("online correction value out of range".into());
        }
        if self.scale_min >= 1.0 || self.scale_max <= 1.0 || self.half_life_secs < 60.0 * self.update_secs as f64 || self.persist_secs < self.update_secs as f64 {
            return Err("online correction scale bounds must straddle 1 and the half-life must span many updates".into());
        }
        Ok(())
    }

    fn decay(&self, secs: f64) -> f64 {
        0.5f64.powf(self.update_secs as f64 / secs)
    }

    fn lambda(&self) -> f64 {
        self.decay(self.half_life_secs)
    }

    fn scale_prior(&self, h: u32) -> f64 {
        self.scale_prior_q * (h as f64 / self.scale_prior_h).powi(3) / self.scale_prior_var
    }

    fn fan_pow(&self, rpm: f64) -> f64 {
        if rpm.is_finite() { rpm.max(0.0).powf(self.fan_exp) } else { f64::NAN }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Rls {
    pub theta: [f64; 2],
    pub r: [f64; 3],
    pub prior: [f64; 2],
    pub st: [f64; 4],
    pub n: u32,
    pub rejected: u32,
    #[serde(default)]
    pub sat: i64,
}

impl Rls {
    pub fn fresh(c: &CorrectionConfig, h: u32) -> Rls {
        let prior = [1.0 / c.p0_bias, c.scale_prior(h)];
        Rls { theta: [0.0, 0.0], r: [prior[0], 0.0, prior[1]], prior, st: [0.0; 4], n: 0, rejected: 0, sat: 0 }
    }

    fn sane(&self) -> bool {
        self.theta.iter().chain(&self.r).chain(&self.prior).chain(&self.st).all(|v| v.is_finite()) && self.r[0] > 0.0 && self.r[2] > 0.0 && self.r[0] * self.r[2] - self.r[1] * self.r[1] > 1e-12 && self.prior.iter().all(|v| *v > 0.0)
    }

    pub fn bounded(&self, c: &CorrectionConfig) -> bool {
        self.sane() && self.theta[0].abs() <= c.bias_max && self.theta[1] >= c.scale_min - 1.0 && self.theta[1] <= c.scale_max - 1.0
    }

    fn saturated(&self, c: &CorrectionConfig) -> bool {
        self.theta[0].abs() >= c.sat_frac * c.bias_max || self.theta[1] <= c.sat_frac * (c.scale_min - 1.0) || self.theta[1] >= c.sat_frac * (c.scale_max - 1.0)
    }

    pub fn drifting(&self, c: &CorrectionConfig, epoch: i64) -> bool {
        self.sat != 0 && epoch - self.sat > c.drift_secs
    }

    fn persist(&mut self, c: &CorrectionConfig, x0: f64, xw: f64) {
        if self.n == 0 {
            self.st = [x0, xw, 0.0, 0.0];
        }
        let a = c.decay(c.persist_secs);
        let (d0, d1) = (x0 - self.st[0], xw - self.st[1]);
        self.st[0] += (1.0 - a) * d0;
        self.st[1] += (1.0 - a) * d1;
        self.st[2] = a * (self.st[2] + (1.0 - a) * d0 * d0);
        self.st[3] = a * (self.st[3] + (1.0 - a) * d0 * d1);
    }

    pub fn kappa(&self, c: &CorrectionConfig) -> f64 {
        ((self.st[3] + c.kappa_eps) / (self.st[2] + c.kappa_eps)).clamp(0.0, 1.0)
    }

    fn project(&self, c: &CorrectionConfig, bv: [f64; 2]) -> [f64; 2] {
        let (bounds, scales) = ((-c.bias_max, c.bias_max), (c.scale_min - 1.0, c.scale_max - 1.0));
        let [b, s] = self.theta;
        let cb = b.clamp(bounds.0, bounds.1);
        if cb != b {
            return [cb, ((bv[1] - self.r[1] * cb) / self.r[2]).clamp(scales.0, scales.1)];
        }
        let cs = s.clamp(scales.0, scales.1);
        if cs != s {
            return [((bv[0] - self.r[1] * cs) / self.r[0]).clamp(bounds.0, bounds.1), cs];
        }
        [b, s]
    }

    pub fn update(&mut self, c: &CorrectionConfig, resid: f64, response: f64, ratio: f64, epoch: i64) {
        let before = *self;
        let xw = response * ratio;
        let y = resid - (xw - response);
        let lambda = c.lambda();
        let mut bv = [self.r[0] * self.theta[0] + self.r[1] * self.theta[1], self.r[1] * self.theta[0] + self.r[2] * self.theta[1]];
        bv = [lambda * bv[0], lambda * bv[1]];
        let mut r = [lambda * self.r[0] + (1.0 - lambda) * self.prior[0], lambda * self.r[1], lambda * self.r[2] + (1.0 - lambda) * self.prior[1]];
        r[0] += 1.0;
        r[1] += xw;
        r[2] += xw * xw;
        bv[0] += y;
        bv[1] += y * xw;
        let det = r[0] * r[2] - r[1] * r[1];
        self.r = r;
        self.theta = [(r[2] * bv[0] - r[1] * bv[1]) / det, (r[0] * bv[1] - r[1] * bv[0]) / det];
        self.persist(c, response, xw);
        if !self.sane() {
            let p = before.prior;
            *self = Rls { theta: if before.sane() { before.theta } else { [0.0, 0.0] }, r: [p[0], 0.0, p[1]], prior: p, st: [response, if xw.is_finite() { xw } else { response }, 0.0, 0.0], n: before.n, rejected: before.rejected + 1, sat: 0 };
            return;
        }
        self.theta = self.project(c, bv);
        self.sat = if self.saturated(c) { if self.sat == 0 { epoch } else { self.sat } } else { 0 };
        self.n += 1;
    }

    pub fn delta(&self, c: &CorrectionConfig, response: f64) -> f64 {
        if self.n < c.min_updates {
            return 0.0;
        }
        self.theta[0] + self.theta[1] * response
    }

    pub fn delta_planner(&self, c: &CorrectionConfig, response: f64, current: f64) -> f64 {
        self.delta(c, response) + self.delta_direct(c, current) - self.delta(c, current)
    }

    pub fn delta_direct(&self, c: &CorrectionConfig, response: f64) -> f64 {
        if self.n < c.min_updates {
            return 0.0;
        }
        let kappa = self.kappa(c);
        let xhat = self.st[1] - kappa * self.st[0] + kappa * response;
        self.theta[0] + self.theta[1] * xhat + (xhat - response)
    }
}

#[derive(Clone, Debug)]
struct Sample {
    epoch: i64,
    water: f64,
    ctl: [f64; 3],
    fp: f64,
    live: Vec<Live>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Shown {
    pub h: u32,
    pub bias: f64,
    pub scale: f64,
    pub delta: f64,
    pub updates: u32,
    pub acting: bool,
    pub drift: bool,
    pub kappa: f64,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    digest: String,
    horizons: BTreeMap<u32, Rls>,
}

pub struct Corrector {
    cfg: CorrectionConfig,
    horizons: BTreeMap<u32, Rls>,
    ring: VecDeque<Sample>,
    last_epoch: Option<i64>,
    last_water: Option<f64>,
    changed: i64,
    bad: i64,
    next_at: i64,
    live: Vec<Live>,
    digest: u64,
    path: PathBuf,
    dirty: bool,
    saved_at: i64,
}

impl Corrector {
    pub const FILE: &'static str = "online_correction.json";
    const VERSION: u32 = 2;
    const MAX_GAP_SECS: i64 = 10;

    pub fn new(cfg: &CorrectionConfig, dir: &Path, digest: u64) -> Corrector {
        let mut c = Corrector { cfg: cfg.clone(), horizons: BTreeMap::new(), ring: VecDeque::new(), last_epoch: None, last_water: None, changed: 0, bad: i64::MIN / 2, next_at: 0, live: Vec::new(), digest, path: dir.join(Self::FILE), dirty: false, saved_at: i64::MIN / 2 };
        if cfg.enabled && digest != 0 {
            c.load();
        }
        c
    }

    fn load(&mut self) {
        let Some(s) = std::fs::read_to_string(&self.path).ok().and_then(|t| serde_json::from_str::<Saved>(&t).ok()) else { return };
        if s.version != Self::VERSION || s.digest != format!("{:016x}", self.digest) {
            log::info!("online correction: stored state belongs to another model or version, discarded");
            return;
        }
        self.horizons = s.horizons.into_iter().filter(|(_, r)| r.bounded(&self.cfg)).collect();
    }

    pub fn save(&mut self, wall: i64, force: bool) {
        if !self.cfg.enabled || self.digest == 0 || !self.dirty || (!force && wall - self.saved_at < self.cfg.save_secs) {
            return;
        }
        self.saved_at = wall;
        let text = serde_json::to_string(&Saved { version: Self::VERSION, digest: format!("{:016x}", self.digest), horizons: self.horizons.clone() }).unwrap_or_default();
        let tmp = self.path.with_extension("json.tmp");
        match std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &self.path)) {
            Ok(()) => self.dirty = false,
            Err(e) => log::warn!("online correction: state not saved ({e})"),
        }
    }

    pub fn enabled(&self) -> bool {
        self.cfg.enabled
    }

    pub fn hold_secs(&self) -> i64 {
        self.cfg.restart_hold_secs
    }

    #[cfg(test)]
    pub fn state(&self) -> &BTreeMap<u32, Rls> {
        &self.horizons
    }

    pub fn feed(&mut self, epoch: i64, ok: bool, water: Option<f64>, ctl: [f64; 3], live: &[Live]) {
        if !self.cfg.enabled {
            return;
        }
        let water = water.filter(|w| w.is_finite());
        if self.last_epoch == Some(epoch) {
            self.live = live.to_vec();
            if let (Some(s), Some(w)) = (self.ring.back_mut().filter(|s| s.epoch == epoch), water.filter(|_| ok && !live.is_empty())) {
                *s = Sample { epoch, water: w, ctl, fp: self.cfg.fan_pow(ctl[0]), live: live.to_vec() };
                self.last_water = Some(w);
            }
            return;
        }
        let gap = self.last_epoch.is_some_and(|p| epoch < p || epoch - p > Self::MAX_GAP_SECS);
        let jump = water.zip(self.last_water).is_some_and(|(a, b)| (a - b).abs() > self.cfg.jump_k);
        if water != self.last_water {
            self.changed = epoch;
        }
        (self.last_epoch, self.last_water) = (Some(epoch), water);
        self.live = live.to_vec();
        let Some(w) = water.filter(|_| ok && !gap && !jump && !live.is_empty()) else {
            self.bad = epoch;
            self.ring.clear();
            return;
        };
        self.ring.push_back(Sample { epoch, water: w, ctl, fp: self.cfg.fan_pow(ctl[0]), live: live.to_vec() });
        let keep = live.iter().map(|l| l.h as i64).max().unwrap_or(0);
        while self.ring.front().is_some_and(|s| s.epoch < epoch - keep) {
            self.ring.pop_front();
        }
        if epoch < self.next_at {
            return;
        }
        let mut done = false;
        for l in live {
            let h = l.h as i64;
            if self.bad > epoch - h || self.changed <= epoch - h {
                continue;
            }
            let at = self.ring.partition_point(|s| s.epoch < epoch - h);
            let Some(old) = self.ring.get(at).filter(|s| s.epoch == epoch - h) else { continue };
            let held = (0..3).all(|k| {
                let (lo, hi) = self.ring.iter().skip(at).map(|s| s.ctl[k]).fold((f64::INFINITY, f64::NEG_INFINITY), |a, v| (a.0.min(v), a.1.max(v)));
                hi - lo <= self.cfg.hold[k]
            });
            if !held {
                continue;
            }
            let Some(pred) = old.live.iter().find(|x| x.h == l.h) else { continue };
            let resid = (w - old.water) - pred.pred;
            let ratio = self.ratio(at);
            let r = self.horizons.entry(l.h).or_insert_with(|| Rls::fresh(&self.cfg, l.h));
            if resid.abs() > self.cfg.resid_max {
                r.rejected += 1;
                continue;
            }
            r.update(&self.cfg, resid, pred.response, ratio, epoch);
            done = true;
        }
        if done {
            self.next_at = epoch + self.cfg.update_secs;
            self.dirty = true;
        }
    }

    fn ratio(&self, at: usize) -> f64 {
        let old = &self.ring[at];
        let (sum, n) = self.ring.iter().skip(at).fold((0.0, 0usize), |a, s| (a.0 + s.fp, a.1 + 1));
        if !(old.ctl[0] > self.cfg.fan_min) || !sum.is_finite() || n == 0 {
            return 1.0;
        }
        (sum / n as f64 / old.fp).clamp(self.cfg.ratio_clip[0], self.cfg.ratio_clip[1])
    }

    pub fn delta(&self, h: u32, response: f64) -> f64 {
        if !self.cfg.enabled {
            return 0.0;
        }
        self.horizons.get(&h).map_or(0.0, |r| r.delta(&self.cfg, response))
    }

    pub fn delta_direct(&self, h: u32, response: f64) -> f64 {
        if !self.cfg.enabled {
            return 0.0;
        }
        self.horizons.get(&h).map_or(0.0, |r| r.delta_direct(&self.cfg, response))
    }

    pub fn delta_planner(&self, h: u32, response: f64, current: f64) -> f64 {
        if !self.cfg.enabled {
            return 0.0;
        }
        self.horizons.get(&h).map_or(0.0, |r| r.delta_planner(&self.cfg, response, current))
    }

    fn drifting_at(&self, r: &Rls) -> bool {
        self.cfg.enabled && self.last_epoch.is_some_and(|e| r.drifting(&self.cfg, e))
    }

    pub fn drifting(&self) -> Vec<u32> {
        self.horizons.iter().filter(|(_, r)| self.drifting_at(r)).map(|(h, _)| *h).collect()
    }

    pub fn shown(&self) -> Vec<Shown> {
        self.horizons
            .iter()
            .map(|(h, r)| {
                let response = self.live.iter().find(|l| l.h == *h).map_or(0.0, |l| l.response);
                Shown { h: *h, bias: r.theta[0], scale: 1.0 + r.theta[1], delta: r.delta_direct(&self.cfg, response), updates: r.n, acting: r.n >= self.cfg.min_updates, drift: self.drifting_at(r), kappa: r.kappa(&self.cfg) }
            })
            .collect()
    }
}

pub struct Corrected<'a> {
    inner: &'a dyn Model,
    corr: &'a Corrector,
    direct: bool,
    current: RefCell<HashMap<u32, f64>>,
}

impl<'a> Corrected<'a> {
    pub fn planner(inner: &'a dyn Model, corr: &'a Corrector) -> Corrected<'a> {
        Corrected { inner, corr, direct: false, current: RefCell::new(HashMap::new()) }
    }

    pub fn direct(inner: &'a dyn Model, corr: &'a Corrector) -> Corrected<'a> {
        Corrected { direct: true, ..Self::planner(inner, corr) }
    }

    fn current(&self, horizon_s: u32) -> Result<f64, String> {
        if let Some(r) = self.current.borrow().get(&horizon_s) {
            return Ok(*r);
        }
        let r = self.inner.forecast(&HashMap::new(), 0, horizon_s)?.response;
        self.current.borrow_mut().insert(horizon_s, r);
        Ok(r)
    }
}

impl Model for Corrected<'_> {
    fn observe(&mut self, _: &HashMap<String, f64>, _: i64) {}
    fn identified(&self) -> (bool, bool) {
        self.inner.identified()
    }
    fn ready(&self) -> bool {
        self.inner.ready()
    }
    fn forecast(&self, hold: &HashMap<String, f64>, rollout_s: u32, horizon_s: u32) -> Result<Forecast, String> {
        let f = self.inner.forecast(hold, rollout_s, horizon_s)?;
        let delta = if self.direct { self.corr.delta_direct(horizon_s, f.response) } else { self.corr.delta_planner(horizon_s, f.response, self.current(horizon_s)?) };
        Ok(Forecast { water: f.water + delta, ..f })
    }
}

#[cfg(test)]
#[path = "correct_tests.rs"]
mod tests;
