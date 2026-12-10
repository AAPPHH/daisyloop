use crate::d5::{Actuator, ModeStore, Ownership, Saved, Setting, Spec, TargetStore};
use crate::correct::{Corrected, Corrector, CorrectionConfig};
use crate::model::{Axis, Model, Operating, Plan, Planner, Temps, XgbModel};
use crate::protocol::{Alarm, AlarmKind, Control as PControl, ControlKind, Drive, Limit, Mode, ModelInfo, Predicted, StepStatus, Correction};
use crate::{Config, Row};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};

#[derive(Clone, Debug, PartialEq)]
pub struct Calibration {
    points: Vec<(f64, f64)>,
}

impl Calibration {
    pub fn new(points: &[[f64; 2]]) -> Result<Calibration, String> {
        let p: Vec<(f64, f64)> = points.iter().map(|x| (x[0], x[1])).collect();
        let sorted = p.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 >= w[0].1);
        if p.len() < 2 || !sorted || p.iter().any(|x| !x.0.is_finite() || !x.1.is_finite() || x.1 < 0.0) {
            return Err("curve needs at least two points with rising duty and non-falling rpm".into());
        }
        Ok(Calibration { points: p })
    }
    fn interp(from: &[(f64, f64)], x: f64) -> f64 {
        let (first, last) = (from[0], from[from.len() - 1]);
        if x <= first.0 {
            return first.1;
        }
        if x >= last.0 {
            return last.1;
        }
        let i = from.windows(2).position(|w| x <= w[1].0).unwrap();
        let (a, b) = (from[i], from[i + 1]);
        a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0)
    }
    pub fn rpm(&self, duty: f64) -> f64 {
        Self::interp(&self.points, duty)
    }
    pub fn at(&self, x: f64) -> f64 {
        Self::interp(&self.points, x)
    }
    pub fn duty(&self, rpm: f64) -> f64 {
        let flipped: Vec<(f64, f64)> = self.points.iter().map(|p| (p.1, p.0)).collect();
        let mut dedup: Vec<(f64, f64)> = Vec::new();
        for p in flipped {
            if dedup.last().is_none_or(|l| p.0 > l.0) {
                dedup.push(p);
            }
        }
        if dedup.len() < 2 {
            return self.points[0].0;
        }
        Self::interp(&dedup, rpm)
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ChannelOverride {
    pub floor_duty: Option<f64>,
    pub max_duty: Option<f64>,
    pub step_up_rpm: Option<f64>,
    pub step_down_rpm: Option<f64>,
    pub down_step_duty: Option<f64>,
    pub deadband_duty: Option<f64>,
    pub slew_quantum_duty: Option<f64>,
    pub autostart_active: Option<bool>,
    pub curve: Option<Vec<[f64; 2]>>,
    pub rpm_tolerance: Option<f64>,
    pub alarm_rpm: Option<f64>,
    pub start_duty: Option<f64>,
    pub daily_writes: Option<u32>,
    pub min_curve: Option<Vec<[f64; 2]>>,
    pub min_run_secs: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct ChannelConfig {
    pub floor_duty: f64,
    pub max_duty: f64,
    pub step_up_rpm: f64,
    pub step_down_rpm: f64,
    pub deadband_duty: f64,
    pub slew_quantum_duty: f64,
    pub autostart_active: bool,
    pub curve: Vec<[f64; 2]>,
    pub rpm_tolerance: f64,
    pub alarm_rpm: f64,
    pub start_duty: f64,
    pub daily_writes: u32,
    pub min_curve: Vec<[f64; 2]>,
    pub min_run_secs: f64,
}

impl ChannelConfig {
    pub fn defaults(kind: ControlKind) -> ChannelConfig {
        match kind {
            ControlKind::Fan => ChannelConfig { floor_duty: 0.0, max_duty: 100.0, step_up_rpm: 700.0, step_down_rpm: 150.0, deadband_duty: 2.0, slew_quantum_duty: 0.5, autostart_active: false, curve: vec![[0.0, 0.0], [100.0, 1470.0]], rpm_tolerance: 0.25, alarm_rpm: 1.0, start_duty: 20.0, daily_writes: 10_000, min_curve: vec![[35.0, 20.0], [38.0, 54.4], [42.0, 100.0]], min_run_secs: 600.0 },
            ControlKind::Pump => ChannelConfig { floor_duty: 15.0, max_duty: 100.0, step_up_rpm: 1000.0, step_down_rpm: 200.0, deadband_duty: 2.0, slew_quantum_duty: 0.5, autostart_active: false, curve: vec![[0.0, 2000.0], [19.8, 2570.0], [100.0, 4800.0]], rpm_tolerance: 0.3, alarm_rpm: 1800.0, start_duty: 0.0, daily_writes: 10_000, min_curve: vec![[35.0, 15.0], [36.0, 100.0]], min_run_secs: 0.0 },
        }
    }
    pub fn resolve(kind: ControlKind, o: &ChannelOverride) -> Result<ChannelConfig, String> {
        let d = ChannelConfig::defaults(kind);
        let c = ChannelConfig {
            floor_duty: o.floor_duty.unwrap_or(d.floor_duty),
            max_duty: o.max_duty.unwrap_or(d.max_duty),
            step_up_rpm: o.step_up_rpm.unwrap_or(d.step_up_rpm),
            step_down_rpm: o.step_down_rpm.unwrap_or(d.step_down_rpm),
            deadband_duty: o.deadband_duty.unwrap_or(d.deadband_duty),
            slew_quantum_duty: o.slew_quantum_duty.unwrap_or(d.slew_quantum_duty),
            autostart_active: o.autostart_active.unwrap_or(d.autostart_active),
            curve: o.curve.clone().unwrap_or(d.curve),
            rpm_tolerance: o.rpm_tolerance.unwrap_or(d.rpm_tolerance),
            alarm_rpm: o.alarm_rpm.unwrap_or(d.alarm_rpm),
            start_duty: o.start_duty.unwrap_or(d.start_duty),
            daily_writes: o.daily_writes.unwrap_or(d.daily_writes),
            min_curve: o.min_curve.clone().unwrap_or(d.min_curve),
            min_run_secs: o.min_run_secs.unwrap_or(d.min_run_secs),
        };
        let all = [c.floor_duty, c.max_duty, c.step_up_rpm, c.step_down_rpm, c.deadband_duty, c.slew_quantum_duty, c.rpm_tolerance, c.alarm_rpm, c.start_duty];
        if all.iter().any(|v| !v.is_finite()) || c.floor_duty < Spec::of(kind).hard_min || c.max_duty > 100.0 || c.floor_duty > c.max_duty {
            return Err("duty floor and ceiling must satisfy hard minimum <= floor <= max <= 100".into());
        }
        if c.step_up_rpm <= 0.0 || c.step_down_rpm <= 0.0 || c.deadband_duty < 0.0 || c.slew_quantum_duty < 0.01 || !(0.0..=1.0).contains(&c.rpm_tolerance) || c.alarm_rpm < 0.0 || c.start_duty < 0.0 || c.start_duty > c.max_duty {
            return Err("step, deadband, slew quantum (at least 0.01), tolerance or alarm value out of range".into());
        }
        if c.floor_duty <= 0.0 && c.start_duty <= 0.0 {
            return Err("a channel whose floor is 0 needs a start_duty above 0".into());
        }
        if c.start_duty > 0.0 && c.deadband_duty > c.start_duty {
            return Err("deadband_duty must not exceed start_duty".into());
        }
        Calibration::new(&c.curve)?;
        if !c.min_run_secs.is_finite() || c.min_run_secs < 0.0 || c.min_curve.iter().any(|p| !(0.0..=100.0).contains(&p[1])) {
            return Err("min_curve duty must be within 0..100 and min_run_secs must not be negative".into());
        }
        Calibration::new(&c.min_curve).map_err(|_| "min_curve needs at least two points with rising water temperature and non-falling duty".to_string())?;
        Ok(c)
    }
    pub fn calibration(&self) -> Calibration {
        Calibration::new(&self.curve).unwrap()
    }
    pub fn min_calibration(&self) -> Calibration {
        Calibration::new(&self.min_curve).unwrap()
    }
    pub fn commandable(&self, duty: f64, zero_ok: bool) -> f64 {
        let d = duty.clamp(self.floor_duty, self.max_duty);
        if self.start_duty <= 0.0 || d >= self.start_duty {
            return d;
        }
        if zero_ok && self.floor_duty <= 0.0 && d < self.start_duty / 2.0 { 0.0 } else { self.start_duty }
    }
}

#[derive(Deserialize, Serialize, Clone, Debug)]
#[serde(default)]
pub struct StepTestConfig {
    pub fan: Vec<[f64; 2]>,
    pub pump: Vec<[f64; 2]>,
}

impl Default for StepTestConfig {
    fn default() -> Self {
        StepTestConfig {
            fan: vec![[100.0, 600.0], [80.0, 600.0], [60.0, 600.0], [40.0, 600.0], [100.0, 600.0]],
            pump: vec![[100.0, 600.0], [70.0, 600.0], [50.0, 600.0], [100.0, 600.0]],
        }
    }
}

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct ControlConfig {
    pub fan: ChannelOverride,
    pub pump: ChannelOverride,
    pub step_test: StepTestConfig,
    pub plan_secs: f64,
    pub decision_secs: Option<f64>,
    pub write_secs: f64,
    pub horizon_secs: u32,
    pub rollout_secs: u32,
    pub fan_candidates: usize,
    pub pump_candidates: usize,
    pub weight: Option<f64>,
    pub weight_span_k: Option<f64>,
    pub water_target: Option<f64>,
    pub target_min: f64,
    pub target_max: f64,
    pub start_offset: f64,
    pub stop_offset: f64,
    #[serde(skip, default = "ControlConfig::default_live")]
    pub target: f64,
    pub pump_noise: f64,
    pub plan_hysteresis_k: f64,
    #[serde(skip)]
    pub switch_cost: f64,
    pub refine_steps: usize,
    pub refine_min_rpm: f64,
    pub water_plan_limit: Option<f64>,
    pub water_limit: f64,
    pub water_top_limit: f64,
    pub stale_secs: f64,
    pub slow_stale_secs: f64,
    pub pump_low_secs: f64,
    pub fan_stop_secs: f64,
    pub fan_stop_water: Option<f64>,
    pub fan_start_water: Option<f64>,
    pub bound_drop_k: f64,
    pub bound_hold_secs: f64,
    pub bound_raise_cap: u32,
    pub bound_raise_step: f64,
    pub cpu_power_channel: String,
    pub gpu_power_channel: String,
    pub follow_settle_secs: f64,
    pub follow_secs: f64,
    pub water_channel: String,
    pub model_spec: String,
    pub model_file: String,
    pub correction: CorrectionConfig,
    pub history_secs: u64,
    pub seed_secs: i64,
    pub seed_max_gap_secs: i64,
}

impl Default for ControlConfig {
    fn default() -> Self {
        ControlConfig {
            fan: ChannelOverride::default(),
            pump: ChannelOverride::default(),
            step_test: StepTestConfig::default(),
            plan_secs: 1.0,
            decision_secs: None,
            write_secs: 1.0,
            horizon_secs: 120,
            rollout_secs: 120,
            fan_candidates: 7,
            pump_candidates: 5,
            weight: None,
            weight_span_k: None,
            water_target: None,
            target_min: 32.0,
            target_max: 36.0,
            start_offset: 1.0,
            stop_offset: 2.5,
            target: Self::DEFAULT_TARGET,
            pump_noise: 0.5,
            plan_hysteresis_k: 0.3,
            switch_cost: 0.0,
            refine_steps: 6,
            refine_min_rpm: 50.0,
            water_plan_limit: None,
            water_limit: 48.0,
            water_top_limit: 50.0,
            stale_secs: 10.0,
            slow_stale_secs: 60.0,
            pump_low_secs: 3.0,
            fan_stop_secs: 10.0,
            fan_stop_water: None,
            fan_start_water: None,
            bound_drop_k: 1.0,
            bound_hold_secs: 900.0,
            bound_raise_cap: 120,
            bound_raise_step: 8.0,
            cpu_power_channel: "/intelcpu/0/power/0".into(),
            gpu_power_channel: "nvml/0/power".into(),
            follow_settle_secs: 15.0,
            follow_secs: 60.0,
            water_channel: "d5next/water/temp".into(),
            model_spec: "feature_spec_deploy.json".into(),
            model_file: "model_deploy.json".into(),
            correction: CorrectionConfig::default(),
            history_secs: 6 * 3600,
            seed_secs: 7200,
            seed_max_gap_secs: 900,
        }
    }
}

impl ControlConfig {
    pub const WATER_MIN: f64 = 5.0;
    pub const WATER_MAX: f64 = 80.0;
    pub const DEFAULT_TARGET: f64 = 34.0;
    pub const TARGET_GAP_K: f64 = 0.5;
    pub const PLAN_MAX_SECS: f64 = 30.0;
    pub const STEP_MIN_SECS: f64 = 30.0;
    pub const TARGET_HEADROOM_K: f64 = 3.0;
    fn default_live() -> f64 {
        Self::DEFAULT_TARGET
    }
    pub fn legacy_keys(&self) -> Vec<&'static str> {
        [("weight", self.weight), ("weight_span_k", self.weight_span_k), ("water_plan_limit", self.water_plan_limit)].into_iter().filter(|(_, v)| v.is_some()).map(|(k, _)| k).collect()
    }
    pub fn slew_keys(&self) -> Vec<&'static str> {
        [("decision_secs", self.decision_secs), ("fan.down_step_duty", self.fan.down_step_duty), ("pump.down_step_duty", self.pump.down_step_duty)].into_iter().filter(|(_, v)| v.is_some()).map(|(k, _)| k).collect()
    }
    pub fn default_target(&self) -> f64 {
        self.water_target.or_else(|| self.water_plan_limit.map(|l| l - self.weight.unwrap_or(0.5) * self.weight_span_k.unwrap_or(5.0))).unwrap_or(Self::DEFAULT_TARGET)
    }
    pub fn clamp_target(&self, celsius: f64) -> f64 {
        celsius.clamp(self.target_min, self.target_max)
    }
    pub fn fan_start(&self) -> f64 {
        self.fan_start_water.map_or(self.target - self.start_offset, |a| a.min(self.target - Self::TARGET_GAP_K))
    }
    pub fn fan_stop(&self) -> f64 {
        self.fan_stop_water.map_or(self.target - self.stop_offset, |a| a).min(self.fan_start() - Self::TARGET_GAP_K)
    }
    pub fn fan_may_stop(&self, water: Option<f64>, stopped: bool) -> bool {
        water.is_some_and(|w| w < if stopped { self.fan_start() } else { self.fan_stop() })
    }
    pub fn validate(&self) -> Result<(), String> {
        let nums = [self.plan_secs, self.write_secs, self.pump_noise, self.plan_hysteresis_k, self.target_min, self.target_max, self.start_offset, self.stop_offset, self.water_limit, self.water_top_limit, self.stale_secs, self.slow_stale_secs, self.pump_low_secs, self.fan_stop_secs, self.bound_drop_k, self.bound_hold_secs, self.bound_raise_step, self.follow_settle_secs, self.follow_secs];
        if nums.iter().any(|v| !v.is_finite() || *v < 0.0) || self.plan_secs < 1.0 || self.plan_secs > Self::PLAN_MAX_SECS || self.write_secs < 1.0 || self.stale_secs < 2.0 || self.slow_stale_secs < self.stale_secs {
            return Err("timing or limit value out of range".into());
        }
        if self.horizon_secs == 0 || self.rollout_secs == 0 || self.fan_candidates < 2 || self.pump_candidates < 2 || self.fan_candidates > 16 || self.pump_candidates > 16 {
            return Err("horizon, rollout or candidate count out of range".into());
        }
        for (key, v) in [("water_limit", self.water_limit), ("water_top_limit", self.water_top_limit)] {
            if v > Self::WATER_MAX {
                return Err(format!("{key} {v} is above the {} C plausibility cap of the water sensor", Self::WATER_MAX));
            }
        }
        let optional = [self.weight, self.weight_span_k, self.water_target, self.water_plan_limit, self.fan_start_water, self.fan_stop_water];
        if optional.iter().flatten().any(|v| !v.is_finite()) {
            return Err("water target and fan thresholds must be finite".into());
        }
        if self.water_limit > self.water_top_limit {
            return Err("water_limit must not exceed water_top_limit".into());
        }
        if !(self.target_min - self.stop_offset > Self::WATER_MIN && self.target_min < self.target_max && self.target_max + Self::TARGET_HEADROOM_K <= self.water_limit) {
            return Err(format!("target range must satisfy {} < target_min - stop_offset, target_min < target_max <= water_limit - {}", Self::WATER_MIN, Self::TARGET_HEADROOM_K));
        }
        if !(0.0 < self.start_offset && self.start_offset < self.stop_offset) {
            return Err("offsets must satisfy 0 < start_offset < stop_offset".into());
        }
        if !(self.target_min..=self.target_max).contains(&self.default_target()) {
            return Err("the default water target is outside target_min..target_max".into());
        }
        if let (Some(start), Some(stop)) = (self.fan_start_water, self.fan_stop_water) {
            if stop >= start {
                return Err("fan_stop_water must be below fan_start_water".into());
            }
        }
        if self.bound_raise_cap == 0 {
            return Err("bound_raise_cap must be at least 1".into());
        }
        self.correction.validate()?;
        for (kind, o, steps) in [(ControlKind::Fan, &self.fan, &self.step_test.fan), (ControlKind::Pump, &self.pump, &self.step_test.pump)] {
            let c = ChannelConfig::resolve(kind, o)?;
            if steps.iter().any(|s| !s[0].is_finite() || !s[1].is_finite() || s[0] < c.floor_duty || s[0] > c.max_duty || s[1] < Self::STEP_MIN_SECS) {
                return Err("step test duty outside the floor and ceiling or step shorter than the decision interval".into());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
pub struct Status {
    pub controls: Vec<PControl>,
    pub alarms: Vec<Alarm>,
    pub limits: Vec<Limit>,
    pub model: ModelInfo,
    pub predicted: Option<Predicted>,
    pub step: Option<StepStatus>,
    pub target: f64,
    pub target_min: f64,
    pub target_max: f64,
}

pub(super) struct Chan {
    spec: Spec,
    cfg: ChannelConfig,
    cal: Calibration,
    min: Calibration,
    mode: Mode,
    drive: Drive,
    target: Option<f64>,
    wanted: Option<f64>,
    duty_cmd: Option<f64>,
    wrote_ms: i64,
    goal: Option<f64>,
    out: Option<f64>,
    slew_ms: i64,
    ramp_since: Option<i64>,
    fallback: Option<String>,
    limit_trip: bool,
    hot_trip: bool,
    note: Option<String>,
    release_due: bool,
    follow_since: Option<i64>,
    shadow_stop: bool,
    run_since: Option<i64>,
    chosen: Mode,
    confirmed: bool,
    retry_at: i64,
    trips: u32,
    latched: bool,
    model_since: Option<i64>,
    day: i64,
    used: u32,
    over: bool,
    latch: Option<Latch>,
    released_ms: Option<i64>,
    chatter_ms: i64,
    backoff: u32,
    seen: VecDeque<(i64, f64)>,
    raises: VecDeque<i64>,
}

impl Chan {
    const STALL_RPM: f64 = 100.0;
    fn new(kind: ControlKind, o: &ChannelOverride) -> Chan {
        let cfg = ChannelConfig::resolve(kind, o).unwrap_or_else(|e| {
            log::error!("control: invalid {kind:?} channel config ({e}), defaults used");
            ChannelConfig::defaults(kind)
        });
        Chan { spec: Spec::of(kind), cal: cfg.calibration(), min: cfg.min_calibration(), chosen: if cfg.autostart_active { Mode::Model } else { Mode::Pid }, confirmed: false, retry_at: 0, trips: 0, latched: false, model_since: None, cfg, mode: Mode::Pid, drive: Drive::Firmware, target: None, wanted: None, duty_cmd: None, wrote_ms: 0, goal: None, out: None, slew_ms: 0, ramp_since: None, fallback: None, limit_trip: false, hot_trip: false, note: None, release_due: false, follow_since: None, shadow_stop: false, run_since: None, day: 0, used: 0, over: false, latch: None, released_ms: None, chatter_ms: 0, backoff: 0, seen: VecDeque::new(), raises: VecDeque::new() }
    }
    fn rpm_channel(&self) -> String {
        format!("d5next/{}/rpm", self.spec.name)
    }
    fn duty_channel(&self) -> String {
        format!("d5next/{}/duty", self.spec.name)
    }
    fn rpm_range(&self) -> (f64, f64) {
        (self.cal.rpm(self.cfg.floor_duty), self.cal.rpm(self.cfg.max_duty))
    }
    fn driving(&self) -> bool {
        self.drive != Drive::Firmware
    }
    fn stall_rpm(&self) -> f64 {
        self.cfg.alarm_rpm.max(Self::STALL_RPM.min(0.5 * self.cal.rpm(self.cfg.start_duty)))
    }
    fn stalled(&self, rpm: Option<f64>) -> bool {
        self.cfg.start_duty > 0.0 && self.duty_cmd.is_some_and(|d| d >= self.cfg.start_duty) && rpm.is_some_and(|r| r < self.stall_rpm())
    }
    fn settled(&self, now: i64, settle_ms: i64) -> bool {
        now - self.wrote_ms >= settle_ms || self.ramp_since.is_some_and(|r| now - r >= settle_ms)
    }
    fn spinning(&self, rpm: Option<f64>) -> Option<f64> {
        rpm.filter(|r| self.duty_cmd == Some(0.0) && *r > Self::STALL_RPM)
    }
}

struct Frozen {
    since: i64,
    water: f64,
    lo: f64,
    hi: f64,
    same_since: i64,
    heat_k: f64,
    last: i64,
    latched: bool,
}

impl Frozen {
    fn tripped(&self, now: i64, slow_ms: i64) -> bool {
        now - self.same_since >= Control::FROZEN_MS || now - self.since >= slow_ms || now - self.since >= Control::HEAT_MIN_MS && self.heat_k >= Control::HEAT_MARGIN_K
    }
    fn spread(&self, w: f64) -> f64 {
        w.max(self.hi) - w.min(self.lo)
    }
}

struct Latch {
    duty: f64,
    water: f64,
    low_since: Option<i64>,
}

struct Wants {
    fits: [(f64, f64); 2],
    zero_ok: bool,
    bases: [Operating; 2],
}

enum Outlook {
    Ready(Wants),
    Held(String),
    Failed,
}

struct StepTest {
    fresh: bool,
    chan: usize,
    steps: Vec<[f64; 2]>,
    idx: usize,
    since: i64,
}

pub struct Control {
    cfg: ControlConfig,
    writes: bool,
    chans: Vec<Chan>,
    act: Box<dyn Actuator>,
    store: Ownership,
    modes: ModeStore,
    targets: TargetStore,
    owned: Vec<ControlKind>,
    booted: bool,
    boot_next: i64,
    foreign: Vec<ControlKind>,
    model: Option<Box<dyn Model>>,
    model_error: Option<String>,
    corr: Corrector,
    inputs: Vec<String>,
    fallback_inputs: Vec<String>,
    fed_water: bool,
    shown_raw: Option<f64>,
    last: HashMap<String, (i64, f64)>,
    frozen: Option<Frozen>,
    frozen_slow_ms: i64,
    heat: VecDeque<(i64, f64)>,
    start: i64,
    started: bool,
    plan: Option<(Plan, i64)>,
    plan_prev: Option<(f64, f64)>,
    shown: Option<f64>,
    last_decision: Option<i64>,
    last_write: i64,
    last_release: i64,
    release_gap: i64,
    test: Option<StepTest>,
    since: BTreeMap<(String, String), i64>,
    pump_low: Option<i64>,
    fan_stop: Option<i64>,
    alarms: Vec<Alarm>,
    wall_off: i64,
    restarted: bool,
}

impl Control {
    const NO_HISTORY: &'static str = "Keine Verlaufsdaten, wechselt automatisch sobald Daten vorliegen";
    const RESTORE_MAX_MS: i64 = 900_000;
    const TRIP_COOLDOWN_MS: i64 = 30_000;
    const SLEW_DT_MAX_MS: i64 = 5000;
    const TRIPS_FORGOTTEN_MS: i64 = 3_600_000;
    const RELEASE_GAP_MS: i64 = 2000;
    const RELEASE_GAP_MAX_MS: i64 = 60_000;
    const BOOT_RETRY_MS: i64 = 5000;
    const FOREIGN_RECHECK_MS: i64 = 60_000;
    const FROZEN_MS: i64 = 600_000;
    const FROZEN_SLOW_MS: i64 = 900_000;
    const FROZEN_BAND_K: f64 = 0.01 + 1e-9;
    const FROZEN_RELEASE_K: f64 = 0.05;
    const RATE_REF_S: f64 = 30.0;
    const RAISE_WINDOW_MS: i64 = 3_600_000;
    const HEAT_MIN_MS: i64 = 90_000;
    const HEAT_DELAY_MS: i64 = 31_000;
    const HEAT_MARGIN_K: f64 = 1.0;
    const HEAT_FLOOR_K: f64 = -1.0;
    const HEAT_C: f64 = 12_000.0;
    const HEAT_AMBIENT: f64 = 16.0;
    const HEAT_G_STOP: f64 = 0.5;
    const HEAT_G_FULL: f64 = 24.0;
    const HEAT_EXPONENT: f64 = 1.61;
    const HEAT_FULL_RPM: f64 = 1470.0;

    pub fn new(cfg: &Config, act: Box<dyn Actuator>, model: Result<Box<dyn Model>, String>) -> Control {
        let mut cc = match cfg.control.validate() {
            Ok(()) => cfg.control.clone(),
            Err(e) => {
                log::error!("control: invalid configuration ({e}), defaults used");
                ControlConfig::default()
            }
        };
        let (model, model_error) = match model {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e)),
        };
        let mut chans = vec![Chan::new(ControlKind::Fan, &cc.fan), Chan::new(ControlKind::Pump, &cc.pump)];
        let modes = ModeStore::new(cfg.state_dir());
        let targets = TargetStore::new(cfg.state_dir());
        let legacy = cc.legacy_keys();
        if !cc.slew_keys().is_empty() {
            log::warn!("control: {} ignored, the planner result is now slewed continuously (write_secs, slew_quantum_duty, deadband_duty)", cc.slew_keys().join(", "));
        }
        if !legacy.is_empty() {
            log::warn!("control: {} ignored, the water target replaces weight and water plan limit (default target {:.1} C)", legacy.join(", "), cc.default_target());
        }
        cc.target = targets.read().map_or(cc.default_target(), |t| cc.clamp_target(t));
        let saved = modes.read();
        for c in &mut chans {
            match &saved {
                Some(m) => {
                    if let Some(s) = m.get(c.spec.name) {
                        (c.chosen, c.confirmed) = (s.mode, s.confirmed);
                    }
                }
                None => c.chosen = Mode::Pid,
            }
        }
        let corr = Corrector::new(&cc.correction, &cfg.data_dir, model.as_ref().map_or(0, |m| m.digest()));
        let inputs = model.as_ref().map_or_else(Vec::new, |m| m.inputs());
        let fallback_inputs = model.as_ref().map_or_else(Vec::new, |m| m.fallback_inputs());
        let store = Ownership::new(cfg.state_dir());
        let owned = store.read();
        Control { cfg: cc, writes: cfg.writes_enabled, chans, act, store, modes, targets, owned, booted: false, boot_next: 0, foreign: vec![], model, model_error, corr, inputs, fallback_inputs, fed_water: false, shown_raw: None, last: HashMap::new(), start: 0, started: false, plan: None, plan_prev: None, shown: None, last_decision: None, last_write: i64::MIN / 2, last_release: i64::MIN / 2, release_gap: Self::RELEASE_GAP_MS, test: None, since: BTreeMap::new(), frozen: None, frozen_slow_ms: Self::FROZEN_SLOW_MS, heat: VecDeque::new(), pump_low: None, fan_stop: None, alarms: vec![], wall_off: 0, restarted: false }
    }

    pub fn seed(&mut self, history: &[(i64, HashMap<String, f64>)], now_epoch: i64) -> usize {
        let rows: Vec<(i64, HashMap<String, f64>)> = history.iter().map(|(e, r)| (*e, r.iter().filter(|(c, v)| self.plausible(c, **v)).map(|(c, v)| (c.clone(), *v)).collect())).collect();
        let gap = self.cfg.seed_max_gap_secs;
        let n = self.model.as_mut().map_or(0, |m| m.seed(&rows, now_epoch, gap));
        if n > 0 {
            log::info!("control: model seeded from {n} stored seconds, {} s before start", now_epoch - rows.last().map_or(now_epoch, |r| r.0));
        }
        n
    }

    fn ix(&self, id: &str) -> Result<usize, String> {
        self.chans.iter().position(|c| format!("d5.{}", c.spec.name) == id).ok_or_else(|| "unknown control".to_string())
    }
    fn stale_ms(&self) -> i64 {
        (self.cfg.stale_secs * 1000.0) as i64
    }
    pub fn slow_channel(ch: &str) -> bool {
        ["/ssd/", "/nvme/", "/hdd/", "/memory/"].iter().any(|p| ch.starts_with(p)) && ch.contains("/temperature/")
    }
    fn stale_ms_of(&self, ch: &str) -> i64 {
        if Self::slow_channel(ch) {
            (self.cfg.slow_stale_secs.max(self.cfg.stale_secs) * 1000.0) as i64
        } else {
            self.stale_ms()
        }
    }
    fn fresh(&self, ch: &str, now: i64) -> Option<f64> {
        self.last.get(ch).filter(|(t, v)| now - t <= self.stale_ms_of(ch) && v.is_finite()).map(|x| x.1)
    }
    fn age(&self, ch: &str, now: i64) -> i64 {
        now - self.last.get(ch).map_or(self.start, |x| x.0)
    }
    fn temps(&self, now: i64) -> Temps {
        Temps { water: self.fresh(&self.cfg.water_channel, now) }
    }
    fn watched(&self) -> Vec<String> {
        let mut w = vec![self.cfg.water_channel.clone()];
        for c in &self.chans {
            w.extend([c.rpm_channel(), c.duty_channel()]);
        }
        for i in &self.inputs {
            if !w.contains(i) {
                w.push(i.clone());
            }
        }
        w
    }
    fn identified(&self, i: usize) -> bool {
        let (fan, pump) = self.model.as_ref().map_or((false, false), |m| m.identified());
        if self.chans[i].spec.kind == ControlKind::Fan { fan } else { pump }
    }
    fn ready(&self) -> bool {
        self.model.as_ref().is_some_and(|m| m.ready())
    }
    fn operating(&self, c: &Chan, now: i64) -> Option<Operating> {
        let ch = |s: &str| format!("d5next/{}/{s}", c.spec.name);
        Some(Operating { duty: self.fresh(&ch("duty"), now)?, rpm: self.fresh(&ch("rpm"), now)?, power: self.fresh(&ch("power"), now), current: self.fresh(&ch("current"), now) })
    }
    fn day(&self, now: i64) -> i64 {
        (now + self.wall_off).div_euclid(86_400_000)
    }

    fn global_fault(&self, now: i64) -> Option<(String, bool)> {
        if self.model.is_none() {
            return Some((format!("Modell nicht geladen: {}", self.model_error.clone().unwrap_or_default()), false));
        }
        self.sensor_fault(now)
    }

    fn sensor_fault(&self, now: i64) -> Option<(String, bool)> {
        self.water_fault(now).or_else(|| self.frozen_fault(now))
    }

    fn water_fault(&self, now: i64) -> Option<(String, bool)> {
        let t = self.temps(now);
        let Some(w) = t.water else {
            return Some((format!("Wassertemperatur veraltet (> {:.0} s)", self.cfg.stale_secs), false));
        };
        if w >= self.cfg.water_limit {
            return Some((format!("Wasser {w:.1} °C am Limit {:.0} °C", self.cfg.water_limit), true));
        }
        None
    }

    fn run_fault(&self, now: i64) -> Option<(String, bool)> {
        if self.model.is_none() {
            return Some((format!("Modell nicht geladen: {}", self.model_error.clone().unwrap_or_default()), false));
        }
        self.water_fault(now)
    }

    fn disown(&mut self, kind: ControlKind) {
        if self.owned.contains(&kind) {
            let next: Vec<ControlKind> = self.owned.iter().copied().filter(|k| *k != kind).collect();
            match self.store.store(&next) {
                Ok(()) => self.owned = next,
                Err(e) => log::error!("control: ownership marker could not be cleared: {e}"),
            }
        }
    }

    fn boot_check(&mut self, now: i64) {
        if now < self.boot_next || (self.booted && self.foreign.is_empty()) {
            return;
        }
        self.boot_next = now + if self.booted { Self::FOREIGN_RECHECK_MS } else { Self::BOOT_RETRY_MS };
        let readings = match self.act.modes() {
            Ok(r) => r,
            Err(e) => {
                if !self.booted {
                    log::error!("control: check of the D5 mode bytes failed, retrying: {e}");
                }
                return;
            }
        };
        let (mut stuck, mut foreign) = (Vec::new(), Vec::new());
        for r in readings {
            let c = self.chans.iter().find(|c| c.spec.kind == r.kind).unwrap();
            if c.driving() || c.release_due {
                continue;
            }
            match (r.mode == 0, self.owned.contains(&r.kind)) {
                (true, owned) if self.writes && (owned || r.kind == ControlKind::Fan) => stuck.push(r.kind),
                (true, _) => foreign.push(r.kind),
                (false, true) => self.disown(r.kind),
                _ => {}
            }
        }
        if !stuck.is_empty() {
            let set: Vec<(ControlKind, Setting)> = stuck.iter().map(|k| (*k, Setting::Firmware)).collect();
            if let Err(e) = self.act.apply(&set) {
                log::error!("control: return of {stuck:?} to the firmware PID failed, retrying: {e}");
                return;
            }
            log::warn!("control: {stuck:?} was found in duty mode at start, returned to the firmware PID");
            for k in stuck {
                self.disown(k);
            }
        }
        if !foreign.is_empty() && self.foreign != foreign {
            log::warn!("control: {foreign:?} is in duty mode but not owned by daisyloop, left untouched");
        }
        self.foreign = foreign;
        self.booted = true;
    }

    fn plausible(&self, ch: &str, v: f64) -> bool {
        v.is_finite() && (ch != self.cfg.water_channel || (ControlConfig::WATER_MIN..=ControlConfig::WATER_MAX).contains(&v))
    }

    fn heat_watts(&self, now: i64) -> f64 {
        let pump = self.chans[1].spec.name;
        [self.cfg.cpu_power_channel.clone(), self.cfg.gpu_power_channel.clone(), format!("d5next/{pump}/power")].iter().filter_map(|c| self.fresh(c, now)).map(|w| w.max(0.0)).sum()
    }

    fn heat_expected_k(&mut self, w: f64, now: i64, dt: i64) -> f64 {
        self.heat.push_back((now, self.heat_watts(now)));
        while self.heat.len() > 1 && self.heat[1].0 <= now - Self::HEAT_DELAY_MS {
            self.heat.pop_front();
        }
        let power = self.heat.front().filter(|h| h.0 <= now - Self::HEAT_DELAY_MS).map_or(0.0, |h| h.1);
        let rpm = self.fresh(&self.chans[0].rpm_channel(), now).unwrap_or(Self::HEAT_FULL_RPM);
        let g = Self::HEAT_G_STOP + (Self::HEAT_G_FULL - Self::HEAT_G_STOP) * (rpm / Self::HEAT_FULL_RPM).clamp(0.0, 1.5).powf(Self::HEAT_EXPONENT);
        (power - g * (w - Self::HEAT_AMBIENT)) * (dt as f64 / 1000.0) / Self::HEAT_C
    }

    fn track_frozen(&mut self, map: &HashMap<String, f64>, now: i64) {
        let Some(w) = map.get(&self.cfg.water_channel).copied() else { return };
        let slow = self.frozen_slow_ms;
        let dt = self.frozen.as_ref().map_or(0, |f| (now - f.last).min(5000));
        let step = self.heat_expected_k(w, now, dt);
        match self.frozen.as_mut().filter(|f| f.spread(w) <= Self::FROZEN_BAND_K + if f.latched { Self::FROZEN_RELEASE_K } else { 0.0 }) {
            Some(f) => {
                if f.spread(w) <= Self::FROZEN_BAND_K {
                    if w != f.water {
                        f.same_since = now;
                    }
                    (f.water, f.lo, f.hi) = (w, f.lo.min(w), f.hi.max(w));
                }
                f.heat_k = (f.heat_k + step).max(Self::HEAT_FLOOR_K);
                f.last = now;
                f.latched |= f.tripped(now, slow);
            }
            None => self.frozen = Some(Frozen { since: now, water: w, lo: w, hi: w, same_since: now, heat_k: 0.0, last: now, latched: false }),
        }
    }

    fn absorb(&mut self, rows: &[Row], now: i64, epoch: i64) {
        let map: HashMap<String, f64> = rows.iter().filter(|r| self.plausible(&r.channel, r.value)).map(|r| (r.channel.clone(), r.value)).collect();
        if self.fresh(&self.cfg.water_channel, now).is_none() {
            self.frozen = None;
        }
        for w in self.watched() {
            if let Some(v) = map.get(&w) {
                self.last.insert(w, (now, *v));
            }
        }
        let mut extra = vec![self.cfg.cpu_power_channel.clone(), self.cfg.gpu_power_channel.clone()];
        for c in &self.chans {
            extra.extend(["power", "current"].iter().map(|s| format!("d5next/{}/{s}", c.spec.name)));
        }
        for ch in extra {
            if let Some(v) = map.get(&ch) {
                self.last.insert(ch, (now, *v));
            }
        }
        self.track_frozen(&map, now);
        self.fed_water = map.contains_key(&self.cfg.water_channel);
        if let Some(m) = self.model.as_mut() {
            m.observe(&map, epoch);
        }
    }

    fn stale_input(&self, now: i64) -> Option<&String> {
        self.inputs.iter().find(|c| self.fresh(c, now).is_none())
    }

    fn stale_fallback_input(&self, now: i64) -> Option<&String> {
        self.fallback_inputs.iter().find(|c| self.fresh(c, now).is_none())
    }

    fn correct(&mut self, now: i64, epoch: i64) {
        if !self.corr.enabled() {
            return;
        }
        let live = self.model.as_ref().map_or_else(Vec::new, |m| m.live());
        let ok = self.fed_water && self.stale_input(now).is_none() && self.frozen_hit(now).is_none() && self.test.is_none() && now - self.start >= self.corr.hold_secs() * 1000 && self.model.as_ref().is_none_or(|m| m.since_reset() >= XgbModel::SETTLE_SECS) && self.operating(&self.chans[0], now).is_some() && self.operating(&self.chans[1], now).is_some();
        let water = self.temps(now).water.filter(|_| self.fed_water);
        let rpm = |i: usize| self.fresh(&self.chans[i].rpm_channel(), now).unwrap_or(f64::NAN);
        self.corr.feed(epoch, ok, water, [rpm(0), rpm(1), self.heat_watts(now)], &live);
        self.corr.save(epoch, false);
    }

    fn raise(&mut self, out: &mut Vec<Alarm>, kind: AlarmKind, channel: &str, message: String, value: Option<f64>, limit: Option<f64>, now: i64) {
        let key = (format!("{kind:?}"), channel.to_string());
        let since = *self.since.entry(key).or_insert(now);
        out.push(Alarm { kind, channel: channel.into(), message, value, limit, since_ms: since + self.wall_off });
    }

    fn refresh_alarms(&mut self, now: i64) {
        let mut out = Vec::new();
        let t = self.temps(now);
        let cfg = self.cfg.clone();
        let hold = |s: Option<i64>, secs: f64| s.is_some_and(|s| now - s >= (secs * 1000.0) as i64);
        if let Some(w) = t.water.filter(|w| *w >= cfg.water_limit) {
            self.raise(&mut out, AlarmKind::WaterHigh, &cfg.water_channel, format!("Wasser {w:.1} °C über {:.0} °C", cfg.water_limit), Some(w), Some(cfg.water_limit), now);
        }
        if let Some(w) = t.water.filter(|w| *w >= cfg.water_top_limit) {
            self.raise(&mut out, AlarmKind::WaterTop, &cfg.water_channel, format!("Wasser {w:.1} °C über der Obergrenze {:.0} °C", cfg.water_top_limit), Some(w), Some(cfg.water_top_limit), now);
        }
        if let Some((w, since, why)) = self.frozen_hit(now) {
            self.raise(&mut out, AlarmKind::WaterFrozen, &cfg.water_channel, format!("Wasserwert {w:.2} °C seit {} s unverändert {why}, Messung unglaubwürdig", (now - since) / 1000), Some(w), None, now);
        }
        let pump = &self.chans[1];
        let (pch, plimit) = (pump.rpm_channel(), pump.cfg.alarm_rpm);
        let prpm = self.fresh(&pch, now);
        self.pump_low = if prpm.is_some_and(|r| r < plimit) { self.pump_low.or(Some(now)) } else { None };
        if hold(self.pump_low, cfg.pump_low_secs) {
            self.raise(&mut out, AlarmKind::PumpLow, &pch, format!("Pumpe unter {plimit:.0} U/min"), prpm, Some(plimit), now);
        }
        let (fch, fduty) = (self.chans[0].rpm_channel(), self.chans[0].duty_channel());
        let fan = &self.chans[0];
        let frpm = self.fresh(&fch, now);
        let stopped = if fan.driving() && fan.duty_cmd.is_some() {
            fan.stalled(frpm) && fan.settled(now, (cfg.follow_settle_secs * 1000.0) as i64)
        } else {
            frpm.is_some_and(|r| r < fan.cfg.alarm_rpm) && self.fresh(&fduty, now).is_some_and(|d| d >= 5.0)
        };
        self.fan_stop = if stopped { self.fan_stop.or(Some(now)) } else { None };
        if hold(self.fan_stop, cfg.fan_stop_secs) {
            self.raise(&mut out, AlarmKind::FanStopped, &fch, "Lüfter steht trotz Duty".into(), self.fresh(&fch, now), None, now);
        }
        for ch in self.watched() {
            let age = self.age(&ch, now);
            if age > self.stale_ms_of(&ch) {
                self.raise(&mut out, AlarmKind::Stale, &ch, format!("{ch} seit {} s ohne Wert", age / 1000), None, None, now);
            }
        }
        let falls: Vec<(String, String)> = self.chans.iter().filter_map(|c| c.fallback.clone().map(|f| (c.rpm_channel(), f))).collect();
        for (ch, f) in falls {
            self.raise(&mut out, AlarmKind::Fallback, &ch, format!("Rückfall auf Firmware-PID: {f}"), None, None, now);
        }
        if !self.booted {
            if let Some(k) = self.owned.first().copied() {
                let ch = self.chans.iter().find(|c| c.spec.kind == k).unwrap().rpm_channel();
                self.raise(&mut out, AlarmKind::Fallback, &ch, "Start: Rückfall auf die Firmware-PID steht aus, wird wiederholt".into(), None, None, now);
            }
        }
        for k in self.foreign.clone() {
            let ch = self.chans.iter().find(|c| c.spec.kind == k).unwrap().rpm_channel();
            let msg = match (self.writes, k) {
                (false, _) if self.owned.contains(&k) => "Kanal steht im Duty-Modus aus einem früheren daisyloop-Lauf und könnte bei 0 % stehen (Schreiben deaktiviert, daisyloop schreibt nichts): sofort d5_abort.exe ausführen",
                (true, _) => "Kanal steht im Duty-Modus, nicht von daisyloop gesetzt, bleibt unberührt",
                (false, ControlKind::Fan) => "Lüfter steht im Duty-Modus und könnte bei 0 % stehen (Schreiben deaktiviert): daisyloop ändert nichts und schützt ihn nicht, bitte Firmware-PID in aquasuite setzen",
                (false, ControlKind::Pump) => "Pumpe steht im Duty-Modus (Schreiben deaktiviert), daisyloop ändert nichts",
            };
            self.raise(&mut out, AlarmKind::Foreign, &ch, msg.into(), None, None, now);
        }
        let over: Vec<(String, u32)> = self.chans.iter().filter(|c| c.over).map(|c| (c.rpm_channel(), c.cfg.daily_writes)).collect();
        for (ch, n) in over {
            self.raise(&mut out, AlarmKind::Budget, &ch, format!("Tagesbudget von {n} Schreibvorgängen erreicht, Duty bleibt auf dem letzten Wert"), None, None, now);
        }
        for h in self.corr.drifting() {
            self.raise(&mut out, AlarmKind::ModelDrift, &format!("correction/{h}"), format!("Modell driftet, Neutraining empfohlen ({h} s)"), None, None, now);
        }
        let active: Vec<(String, String)> = out.iter().map(|a| (format!("{:?}", a.kind), a.channel.clone())).collect();
        self.since.retain(|k, _| active.contains(k));
        self.alarms = out;
    }

    fn fall_back(&mut self, i: usize, why: &str, limit: bool, latch: bool, now: i64) {
        if self.chans[i].mode == Mode::Model || self.chans[i].driving() {
            self.trip(i, why, limit, latch, now);
        }
    }

    fn trip(&mut self, i: usize, why: &str, limit: bool, latch: bool, now: i64) {
        let cooldown = Self::TRIP_COOLDOWN_MS.saturating_mul(1 << self.chans[i].trips.min(8)).min(Self::RESTORE_MAX_MS);
        let c = &mut self.chans[i];
        c.retry_at = now + cooldown;
        c.trips = c.trips.saturating_add(1);
        log::error!("control: {} falls back to the firmware PID: {why}", c.spec.name);
        c.fallback = Some(why.to_string());
        c.limit_trip = limit;
        c.hot_trip = limit;
        c.latched = latch;
        c.mode = Mode::Pid;
        c.release_due = true;
        c.target = None;
        (c.goal, c.out, c.ramp_since) = (None, None, None);
        c.follow_since = None;
        c.shadow_stop = false;
        if self.test.as_ref().is_some_and(|t| t.chan == i) {
            self.test = None;
        }
    }

    fn check_faults(&mut self, now: i64) {
        for i in 0..self.chans.len() {
            if self.chans[i].mode != Mode::Model && !self.chans[i].driving() {
                continue;
            }
            let global = if self.chans[i].mode == Mode::Model { self.run_fault(now) } else { self.water_fault(now) };
            if let Some((g, limit)) = &global {
                self.fall_back(i, g, *limit, false, now);
                continue;
            }
            let c = &self.chans[i];
            let Some(cmd) = c.duty_cmd.filter(|_| c.settled(now, (self.cfg.follow_settle_secs * 1000.0) as i64)) else { continue };
            let (lo, hi) = c.rpm_range();
            let rpm = self.fresh(&c.rpm_channel(), now);
            let spin = c.spinning(rpm);
            let hot = self.temps(now).water.is_some_and(|w| w > self.cfg.target);
            let off = if cmd <= 0.0 && c.cfg.start_duty > 0.0 { rpm.is_none() || spin.is_some() && hot } else { rpm.is_none_or(|r| (r - c.cal.rpm(cmd)).abs() > c.cfg.rpm_tolerance * (hi - lo).max(1.0)) || c.stalled(rpm) };
            let since = if off { c.follow_since.or(Some(now)) } else { None };
            self.chans[i].follow_since = since;
            if since.is_some_and(|s| now - s >= (self.cfg.follow_secs * 1000.0) as i64) {
                self.fall_back(i, &format!("Drehzahl folgt dem Befehl nicht (Soll {:.0}, Ist {})", self.chans[i].cal.rpm(cmd), rpm.map_or("fehlt".into(), |r| format!("{r:.0}"))), false, true, now);
            }
        }
    }

    fn write(&mut self, set: &[(ControlKind, Setting)], now: i64, drive: Drive, exempt: &[ControlKind]) -> bool {
        let day = self.day(now);
        let mut allowed = Vec::new();
        for (k, s) in set {
            let c = self.chans.iter_mut().find(|c| c.spec.kind == *k).unwrap();
            if matches!(s, Setting::Duty(_)) {
                if c.day != day {
                    (c.day, c.used, c.over) = (day, 0, false);
                }
                let leaving_zero = c.duty_cmd == Some(0.0) && matches!(s, Setting::Duty(d) if c.cfg.commandable(*d, true) > 0.0);
                if c.used >= c.cfg.daily_writes && !leaving_zero && !exempt.contains(k) {
                    if !c.over {
                        c.over = true;
                        log::error!("control: {} reached its daily budget of {} duty writes, holding the last value", c.spec.name, c.cfg.daily_writes);
                    }
                    continue;
                }
            }
            let s = match s {
                Setting::Duty(d) => Setting::Duty(c.cfg.commandable(*d, true)),
                other => *other,
            };
            allowed.push((*k, s));
        }
        if allowed.is_empty() {
            return false;
        }
        let mut owned = self.owned.clone();
        for (k, s) in &allowed {
            if matches!(s, Setting::Duty(_)) && !owned.contains(k) {
                owned.push(*k);
            }
        }
        if owned != self.owned {
            if let Err(e) = self.store.store(&owned) {
                for (k, _) in &allowed {
                    let i = self.chans.iter().position(|c| c.spec.kind == *k).unwrap();
                    self.trip(i, &format!("Besitzmarke nicht schreibbar: {e}"), false, true, now);
                }
                return false;
            }
            self.owned = owned;
        }
        match self.act.apply(&allowed) {
            Ok(()) => {
                if !allowed.iter().all(|(k, _)| exempt.contains(k)) {
                    self.last_write = now;
                }
                for (k, s) in &allowed {
                    let c = self.chans.iter_mut().find(|c| c.spec.kind == *k).unwrap();
                    if let Setting::Duty(d) = s {
                        if c.duty_cmd == Some(0.0) && *d > 0.0 {
                            c.run_since = Some(now);
                        }
                        if exempt.contains(k) {
                            c.raises.push_back(now);
                        }
                        c.duty_cmd = Some(*d);
                        c.drive = drive;
                        if drive == Drive::Duty {
                            c.out = Some(*d);
                        }
                        c.wrote_ms = now;
                        c.used += 1;
                        log::info!("control: {} duty {:.1} % written ({}/{} today)", c.spec.name, d, c.used, c.cfg.daily_writes);
                    }
                }
                true
            }
            Err(e) => {
                for (k, _) in &allowed {
                    let i = self.chans.iter().position(|c| c.spec.kind == *k).unwrap();
                    self.trip(i, &format!("Schreibfehler: {e}"), false, true, now);
                }
                false
            }
        }
    }

    fn setpoints(&mut self) -> Option<String> {
        let r = self.act.modes().ok()?;
        Some(r.iter().map(|x| format!("{} {:.1} °C", if x.kind == ControlKind::Fan { "Lüfter" } else { "Pumpe" }, x.setpoint)).collect::<Vec<_>>().join(", "))
    }

    fn try_release(&mut self, now: i64, force: bool) {
        let due: Vec<usize> = (0..self.chans.len()).filter(|i| self.chans[*i].release_due).collect();
        if due.is_empty() || (!force && now - self.last_release < self.release_gap) {
            return;
        }
        self.last_release = now;
        let mine: Vec<usize> = due.iter().copied().filter(|i| self.owned.contains(&self.chans[*i].spec.kind)).collect();
        let set: Vec<(ControlKind, Setting)> = mine.iter().map(|i| (self.chans[*i].spec.kind, Setting::Firmware)).collect();
        let mut r = if set.is_empty() { Ok(()) } else { self.act.apply(&set) };
        if r.is_err() && force {
            r = self.act.apply(&set);
        }
        self.release_gap = if r.is_ok() { Self::RELEASE_GAP_MS } else { (self.release_gap * 2).min(Self::RELEASE_GAP_MAX_MS) };
        let points = if r.is_ok() && due.iter().any(|i| self.chans[*i].limit_trip) { self.setpoints() } else { None };
        for i in due {
            match &r {
                Ok(()) => {
                    let kind = self.chans[i].spec.kind;
                    self.disown(kind);
                    let c = &mut self.chans[i];
                    c.release_due = false;
                    c.drive = Drive::Firmware;
                    (c.duty_cmd, c.goal, c.out, c.ramp_since) = (None, None, None, None);
                    c.note = None;
                    if let (true, Some(p), Some(f)) = (c.limit_trip, &points, c.fallback.as_mut()) {
                        f.push_str(&format!(" (Firmware-Sollwerte: {p})"));
                    }
                    c.limit_trip = false;
                    log::info!("control: {} is back on the firmware PID", c.spec.name);
                }
                Err(e) => {
                    let c = &mut self.chans[i];
                    c.note = Some(format!("Rückfall fehlgeschlagen, neuer Versuch: {e}"));
                    log::error!("control: release of {} failed: {e}", c.spec.name);
                }
            }
        }
    }

    fn step_planned(&self, t: &StepTest) -> f64 {
        self.chans[t.chan].cfg.commandable(t.steps[t.idx][0], true)
    }

    fn step_duty(&self, t: &StepTest, now: i64) -> f64 {
        self.step_planned(t).max(self.bound_duty(t.chan, now).unwrap_or(0.0))
    }

    fn step_overridden(&self, t: &StepTest, now: i64) -> bool {
        self.step_duty(t, now) > self.step_planned(t) + 1e-9
    }

    fn progress_test(&mut self, now: i64) {
        let Some(t) = self.test.as_mut() else { return };
        if t.fresh {
            t.fresh = false;
        } else if now - t.since >= (t.steps[t.idx][1] * 1000.0) as i64 {
            t.idx += 1;
        } else {
            return;
        }
        t.since = now;
        let i = t.chan;
        if t.idx >= t.steps.len() {
            self.test = None;
            self.chans[i].release_due = true;
            return;
        }
        let duty = self.step_duty(self.test.as_ref().unwrap(), now);
        let kind = self.chans[i].spec.kind;
        self.write(&[(kind, Setting::Duty(duty))], now, Drive::Test, &[]);
    }

    fn decide(&mut self, now: i64) {
        let interval = (self.cfg.plan_secs * 1000.0) as i64;
        let fan = &self.chans[0];
        let restart = fan.mode == Mode::Model && fan.duty_cmd == Some(0.0) && self.temps(now).water.is_some_and(|w| !self.cfg.fan_may_stop(Some(w), true));
        let forced = restart || std::mem::take(&mut self.restarted);
        if !(forced || self.last_decision.is_none_or(|t| now - t >= interval)) {
            return;
        }
        self.last_decision = Some(now);
        self.plan = None;
        self.shown = None;
        self.shown_raw = None;
        let outlook = self.outlook(now);
        if !matches!(outlook, Outlook::Failed) {
            self.retarget(now, outlook);
        }
    }

    fn outlook(&mut self, now: i64) -> Outlook {
        let Some(model) = self.model.as_ref() else {
            return Outlook::Held("Modell nicht geladen".into());
        };
        let ops = (self.operating(&self.chans[0], now), self.operating(&self.chans[1], now));
        let (Some(fb), Some(pb)) = ops else {
            return Outlook::Held("Messwerte von Lüfter oder Pumpe veraltet".into());
        };
        let t = self.temps(now);
        if t.water.is_none() {
            return Outlook::Held("Wassertemperatur fehlt, Plan wird gehalten".into());
        }
        if let Some(ch) = self.stale_fallback_input(now) {
            return Outlook::Held(format!("Modelleingang {ch} veraltet (> {:.0} s), Plan wird gehalten", self.cfg.stale_secs));
        }
        let any_active = self.chans.iter().any(|c| c.mode == Mode::Model);
        let free = |c: &Chan| !any_active || c.mode == Mode::Model;
        let (fan_c, pump_c) = (&self.chans[0], &self.chans[1]);
        let plan_t = t;
        let stopped = if fan_c.mode == Mode::Model { fan_c.duty_cmd == Some(0.0) } else { fan_c.shadow_stop };
        let zero_ok = self.cfg.fan_may_stop(plan_t.water, stopped) && !self.dwelling(0, now);
        let fan = Axis { name: "fan", cfg: &fan_c.cfg, cal: &fan_c.cal, free: free(fan_c), base: fb, zero_ok };
        let pump = Axis { name: "pump", cfg: &pump_c.cfg, cal: &pump_c.cal, free: free(pump_c), base: pb, zero_ok: false };
        let corrected = Corrected::planner(model.as_ref(), &self.corr);
        let result = Planner { cfg: &self.cfg }.plan(&corrected, &fan, &pump, &plan_t, self.plan_prev);
        let fits = [fan.fit(result.as_ref().map_or(fb.rpm, |p| p.fan_rpm)), pump.fit(result.as_ref().map_or(pb.rpm, |p| p.pump_rpm))];
        let raw = model.forecast(&HashMap::new(), 0, self.cfg.horizon_secs).ok();
        let direct = Corrected::direct(model.as_ref(), &self.corr).forecast(&HashMap::new(), 0, self.cfg.horizon_secs).ok();
        let plan = match result {
            Ok(p) => p,
            Err(e) => {
                self.model_error = Some(e.clone());
                for i in 0..self.chans.len() {
                    if self.chans[i].mode == Mode::Model {
                        self.fall_back(i, &format!("Modellfehler: {e}"), false, false, now);
                    }
                }
                return Outlook::Failed;
            }
        };
        self.model_error = None;
        self.plan = Some((plan, now));
        self.plan_prev = Some((plan.fan_rpm, plan.pump_rpm));
        self.shown = direct.and_then(|d| t.water.map(|x| x + d.water));
        self.shown_raw = raw.and_then(|d| t.water.map(|x| x + d.water));
        Outlook::Ready(Wants { fits, zero_ok, bases: [fb, pb] })
    }

    fn retarget(&mut self, now: i64, outlook: Outlook) {
        for i in 0..self.chans.len() {
            let ident = self.identified(i);
            let bound = self.bound_duty(i, now).unwrap_or(0.0);
            let c = &mut self.chans[i];
            let bound_rpm = c.cal.rpm(bound);
            let w = match &outlook {
                Outlook::Ready(w) => w,
                Outlook::Held(why) => {
                    c.wanted = (bound > 0.0).then_some(bound_rpm);
                    c.note = Some(why.clone());
                    continue;
                }
                Outlook::Failed => continue,
            };
            let (lo, hi) = c.rpm_range();
            let want = w.fits[i].1.max(bound_rpm);
            c.wanted = Some(want);
            let stop = i == 0 && c.mode != Mode::Model && w.fits[0].0 <= 0.0 && bound <= 0.0;
            if c.mode != Mode::Model && c.shadow_stop && !stop {
                c.run_since = Some(now);
            }
            c.shadow_stop = stop;
            if c.mode != Mode::Model {
                c.target = None;
                c.note = (!ident).then(|| "nicht identifiziert".to_string());
                continue;
            }
            let goal = c.cfg.commandable(c.cal.duty(want.clamp(lo, hi).max(bound_rpm)), i == 0 && w.zero_ok);
            if c.goal.is_none_or(|g| (goal - g).abs() >= c.cfg.deadband_duty.max(f64::EPSILON)) {
                c.goal = Some(goal);
            }
            if !c.driving() || c.duty_cmd.is_none() || c.out.is_none() {
                (c.out, c.slew_ms) = (Some(c.cal.duty(w.bases[i].rpm)), now);
            }
            c.target = c.goal.map(|g| c.cal.rpm(g));
            c.note = None;
        }
    }

    fn slew(&mut self, now: i64) {
        let gap = (self.cfg.write_secs * 1000.0) as i64;
        let mut set = Vec::new();
        for i in 0..self.chans.len() {
            let bound = self.bound_duty(i, now).unwrap_or(0.0);
            let c = &mut self.chans[i];
            let (Some(goal), Some(cur)) = (c.goal, c.out) else { continue };
            if c.mode != Mode::Model || c.release_due {
                continue;
            }
            let dt = (now - c.slew_ms).clamp(0, Self::SLEW_DT_MAX_MS) as f64 / 1000.0;
            c.slew_ms = now;
            let tgt = goal.max(bound);
            let (from, want) = (c.cal.rpm(cur), c.cal.rpm(tgt));
            let new = if want > from { want.min(from + c.cfg.step_up_rpm / Self::RATE_REF_S * dt) } else { want.max(from - c.cfg.step_down_rpm / Self::RATE_REF_S * dt) };
            let mut out = if new == want { tgt } else { c.cal.duty(new) }.max(bound);
            if cur <= 0.0 && tgt > 0.0 && c.cfg.start_duty > 0.0 {
                out = out.max(c.cfg.start_duty);
            }
            if tgt <= 0.0 && c.cfg.start_duty > 0.0 && out < c.cfg.start_duty {
                out = 0.0;
            }
            let duty = c.cfg.commandable(out, out <= 0.0);
            c.out = Some(duty);
            let diff = c.duty_cmd.filter(|_| c.driving()).map_or(f64::INFINITY, |d| (d - duty).abs());
            let reached = (duty - c.cfg.commandable(tgt, tgt <= 0.0)).abs() < 1e-9;
            if diff.is_infinite() || diff >= c.cfg.slew_quantum_duty || reached && diff > 1e-9 {
                if c.duty_cmd == Some(0.0) || duty <= 0.0 || c.drive == Drive::Firmware || now - self.last_write >= gap {
                    set.push((c.spec.kind, Setting::Duty(duty)));
                }
            }
            if !reached || diff > 1e-9 {
                c.ramp_since = c.ramp_since.or(Some(now));
            } else {
                c.ramp_since = None;
            }
        }
        if !set.is_empty() {
            for c in &self.chans {
                if c.mode == Mode::Model && c.driving() && !c.release_due && !set.iter().any(|x| x.0 == c.spec.kind) {
                    if let (Some(out), Some(cmd)) = (c.out, c.duty_cmd) {
                        if (out - cmd).abs() > 1e-9 {
                            set.push((c.spec.kind, Setting::Duty(c.cfg.commandable(out, out <= 0.0))));
                        }
                    }
                }
            }
            self.write(&set, now, Drive::Duty, &[]);
        }
    }

    fn gate(&self, i: usize, confirmed: bool, now: i64) -> Result<(), String> {
        if !self.writes {
            return Err("Schreiben ist deaktiviert (writes_enabled in der Admin-Konfiguration)".into());
        }
        if self.chans[i].spec.kind == ControlKind::Pump && !confirmed {
            return Err("Pumpe: zweite Bestätigung fehlt".into());
        }
        if !self.identified(i) {
            return Err(match &self.model_error {
                Some(e) if self.model.is_none() => format!("Modell nicht geladen: {e}"),
                _ => "Modell: Antwort von Lüfter und Pumpe ist nicht identifiziert, Aktivieren verweigert".into(),
            });
        }
        if self.test.as_ref().is_some_and(|t| t.chan == i) {
            return Err("Stufentest läuft auf diesem Kanal".into());
        }
        if !self.ready() {
            return Err(Self::NO_HISTORY.into());
        }
        match self.global_fault(now) {
            Some((f, _)) => Err(f),
            None => Ok(()),
        }
    }

    fn engage(&mut self, i: usize, mode: Mode, now: i64) -> Result<(), String> {
        let id = format!("d5.{}", self.chans[i].spec.name);
        let c = &mut self.chans[i];
        c.mode = mode;
        c.fallback = None;
        c.limit_trip = false;
        c.hot_trip = false;
        c.latched = false;
        c.note = if mode == Mode::Model { Some("wartet auf die nächste Entscheidung".into()) } else { None };
        c.target = None;
        (c.goal, c.out, c.ramp_since) = (None, None, None);
        c.wanted = None;
        c.follow_since = None;
        c.model_since = (mode == Mode::Model).then_some(now);
        if mode == Mode::Pid && c.driving() && self.test.as_ref().is_none_or(|t| t.chan != i) {
            c.release_due = true;
        }
        if mode == Mode::Pid && self.chans[i].release_due {
            self.try_release(now, true);
            if self.chans[i].release_due {
                return Err("Rückfall auf Firmware-PID fehlgeschlagen, wird wiederholt".into());
            }
        }
        log::info!("control: {id} mode {mode:?}");
        Ok(())
    }

    fn choose(&mut self, i: usize, mode: Mode, confirmed: bool) {
        let confirmed = mode == Mode::Model && confirmed;
        if self.chans[i].chosen == mode && self.chans[i].confirmed == confirmed {
            return;
        }
        (self.chans[i].chosen, self.chans[i].confirmed) = (mode, confirmed);
        let all: HashMap<String, Saved> = self.chans.iter().map(|c| (c.spec.name.to_string(), Saved { mode: c.chosen, confirmed: c.confirmed })).collect();
        if let Err(e) = self.modes.store(&all) {
            log::error!("control: chosen mode could not be stored, it is lost at the next restart: {e}");
        }
    }

    pub fn set_mode(&mut self, id: &str, mode: Mode, confirmed: bool, now: i64) -> Result<(), String> {
        let i = self.ix(id)?;
        if mode == Mode::Pid && self.test.as_ref().is_some_and(|t| t.chan == i) {
            self.test = None;
            self.chans[i].release_due = true;
        }
        if self.chans[i].mode == mode && self.chans[i].fallback.is_none() {
            let res = if mode == Mode::Pid { self.engage(i, mode, now) } else { Ok(()) };
            self.choose(i, mode, confirmed);
            return res;
        }
        if mode == Mode::Model {
            match self.gate(i, confirmed, now) {
                Err(e) if e == Self::NO_HISTORY => {
                    self.choose(i, mode, confirmed);
                    self.chans[i].note = Some(format!("Modell gewählt, wartet: {e}"));
                    return Ok(());
                }
                other => other?,
            }
        }
        self.choose(i, mode, confirmed);
        self.engage(i, mode, now)
    }

    pub fn set_target(&mut self, celsius: f64) -> Result<(), String> {
        if !celsius.is_finite() {
            return Err("Wasser-Ziel muss eine endliche Zahl sein".into());
        }
        let target = self.cfg.clamp_target(celsius);
        if target == self.cfg.target {
            return Ok(());
        }
        self.cfg.target = target;
        if let Err(e) = self.targets.store(target) {
            log::error!("control: water target could not be stored, it is lost at the next restart: {e}");
        }
        log::info!("control: water target {target:.1} C");
        Ok(())
    }

    pub fn start_test(&mut self, id: &str, confirmed: bool, now: i64) -> Result<(), String> {
        let i = self.ix(id)?;
        if !self.writes {
            return Err("Schreiben ist deaktiviert (writes_enabled in der Admin-Konfiguration)".into());
        }
        if !confirmed {
            return Err("Stufentest: Bestätigung fehlt".into());
        }
        if self.test.is_some() || self.chans[i].mode == Mode::Model || self.chans[i].driving() {
            return Err("Stufentest nicht möglich: Kanal aktiv oder Test läuft schon".into());
        }
        if now - self.last_write < (self.cfg.write_secs * 1000.0) as i64 {
            return Err("Schreibpause: letzter Schreibvorgang liegt weniger als write_secs zurück".into());
        }
        if let Some((f, _)) = self.sensor_fault(now) {
            return Err(f);
        }
        let steps = if self.chans[i].spec.kind == ControlKind::Fan { self.cfg.step_test.fan.clone() } else { self.cfg.step_test.pump.clone() };
        if steps.is_empty() {
            return Err("Kein Stufenplan konfiguriert".into());
        }
        self.chans[i].fallback = None;
        self.test = Some(StepTest { fresh: true, chan: i, steps, idx: 0, since: now });
        log::info!("control: step test started on {id}");
        Ok(())
    }

    pub fn stop_test(&mut self, now: i64) -> Result<(), String> {
        let Some(t) = self.test.take() else { return Ok(()) };
        self.chans[t.chan].release_due = true;
        self.try_release(now, true);
        if self.chans[t.chan].release_due { Err("Rückfall auf Firmware-PID fehlgeschlagen, wird wiederholt".into()) } else { Ok(()) }
    }

    pub fn shutdown(&mut self, now: i64) {
        self.test = None;
        for c in &mut self.chans {
            c.mode = Mode::Pid;
            c.release_due |= c.driving();
        }
        self.try_release(now, true);
        self.corr.save(self.wall_off / 1000 + now / 1000, true);
    }

    fn restore(&mut self, now: i64) {
        for i in 0..self.chans.len() {
            let c = &mut self.chans[i];
            if c.mode == Mode::Model && c.model_since.is_some_and(|t| now - t >= Self::TRIPS_FORGOTTEN_MS) {
                c.trips = 0;
            }
            if c.chosen != Mode::Model || c.mode == Mode::Model || c.driving() || c.release_due || now < c.retry_at {
                continue;
            }
            if c.latched {
                c.note = Some(format!("Modell gewählt, bleibt auf PID bis Modell erneut gewählt wird: {}", c.fallback.as_deref().unwrap_or("Kanalfehler")));
                continue;
            }
            let hot = c.hot_trip && self.temps(now).water.is_none_or(|w| w > self.cfg.target);
            let res = if hot { Err("Wasser über dem Planlimit".to_string()) } else { self.gate(i, self.chans[i].confirmed, now).and_then(|_| self.engage(i, Mode::Model, now)) };
            if let Err(e) = res {
                self.chans[i].note = Some(format!("Modell gewählt, wartet: {e}"));
            }
        }
    }

    pub fn step(&mut self, rows: &mut Vec<Row>, now: i64, epoch: i64) {
        if !self.started {
            self.started = true;
            self.start = now;
        }
        self.wall_off = epoch * 1000 - now;
        self.boot_check(now);
        self.absorb(rows, now, epoch);
        self.correct(now, epoch);
        self.refresh_alarms(now);
        self.check_faults(now);
        self.progress_test(now);
        self.track_bounds(now);
        self.enforce_bound(now);
        self.decide(now);
        self.slew(now);
        self.try_release(now, false);
        self.restore(now);
        rows.extend(self.telemetry(now));
    }

    fn telemetry(&self, now: i64) -> Vec<Row> {
        let row = |ch: String, text: String, unit: &str, v: f64, role: &'static str| Row::new("daisyloop", format!("daisyloop/{ch}"), text, "other", unit, v).role(role);
        let mut rows = Vec::new();
        for (i, c) in self.chans.iter().enumerate() {
            let n = c.spec.name;
            rows.push(row(format!("{n}/mode"), format!("{n} mode (1 pid, 2 model)"), "", c.mode as u8 as f64, "input"));
            rows.push(row(format!("{n}/drive"), format!("{n} drive (0 firmware, 1 duty, 2 test)"), "", c.drive as u8 as f64, "input"));
            rows.push(row(format!("{n}/fallback"), format!("{n} fallback active"), "", c.fallback.is_some() as u8 as f64, "aux"));
            rows.push(row(format!("{n}/identified"), format!("{n} response identified by the model (0 means target and forecast are not trustworthy)"), "", self.identified(i) as u8 as f64, "aux"));
            if let Some(t) = c.wanted {
                rows.push(row(format!("{n}/target_rpm"), format!("{n} plan target rpm"), "rpm", t, "aux"));
            }
            if let Some(d) = c.duty_cmd {
                rows.push(row(format!("{n}/duty_cmd"), format!("{n} commanded duty"), "%", d, "input"));
            }
        }
        if let Some((p, _)) = &self.plan {
            let ahead = self.cfg.rollout_secs + self.cfg.horizon_secs;
            if let Some(v) = p.water {
                rows.push(row("plan/water".into(), format!("plan estimate of water temperature, rpm held {} s then {} s change", self.cfg.rollout_secs, self.cfg.horizon_secs), "degC", v, "aux"));
            }
            rows.push(row("plan/feasible".into(), "plan within limits".into(), "", p.feasible as u8 as f64, "aux"));
            rows.push(row("plan/ahead".into(), "plan estimate lookahead".into(), "s", ahead as f64, "aux"));
        }
        if let Some(s) = &self.shown {
            rows.push(row("forecast/water".into(), format!("direct forecast of water temperature in {} s", self.cfg.horizon_secs), "degC", *s, "aux"));
        }
        if let Some(s) = &self.shown_raw {
            rows.push(row("forecast/water_raw".into(), format!("direct forecast of water temperature in {} s without the online correction", self.cfg.horizon_secs), "degC", *s, "aux"));
        }
        for s in self.corr.shown() {
            let h = s.h;
            rows.push(row(format!("correction/{h}/bias"), format!("online correction bias at {h} s"), "K", s.bias, "aux"));
            rows.push(row(format!("correction/{h}/scale"), format!("online correction scale of the fan and pump response term at {h} s"), "", s.scale, "aux"));
            rows.push(row(format!("correction/{h}/delta"), format!("online correction added to the {h} s forecast now (0 until enough updates)"), "K", s.delta, "aux"));
            rows.push(row(format!("correction/{h}/updates"), format!("online correction updates at {h} s"), "", s.updates as f64, "aux"));
            rows.push(row(format!("correction/{h}/drift"), format!("online correction at {h} s sat at its bias or scale bound for more than the drift time (1 yes, retraining recommended)"), "", s.drift as u8 as f64, "aux"));
        }
        if let Some(t) = &self.test {
            rows.push(row("step/phase".into(), "step test phase".into(), "", (t.idx + 1) as f64, "input"));
            rows.push(row("step/duty".into(), "step test duty".into(), "%", self.step_duty(t, now), "input"));
            rows.push(row("step/overridden".into(), "step test duty raised by the rule bound (1 yes)".into(), "", self.step_overridden(t, now) as u8 as f64, "aux"));
        }
        rows
    }

    pub fn status(&self, now: i64) -> Status {
        let controls = self
            .chans
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let (lo, hi) = c.rpm_range();
                let note = c.note.clone().or_else(|| c.spinning(self.fresh(&c.rpm_channel(), now)).filter(|_| c.settled(now, (self.cfg.follow_settle_secs * 1000.0) as i64)).map(|r| format!("Lüfter dreht mit {r:.0} U/min trotz Befehl 0"))).or_else(|| (!self.writes).then(|| "Schreiben deaktiviert".to_string()));
                PControl {
                    id: format!("d5.{}", c.spec.name),
                    label: if c.spec.kind == ControlKind::Pump { "Pumpe (D5 NEXT)".into() } else { "Radiatorlüfter (D5 NEXT)".into() },
                    kind: c.spec.kind,
                    rpm_channel: c.rpm_channel(),
                    duty_channel: c.duty_channel(),
                    mode: c.mode,
                    chosen: c.chosen,
                    allowed: self.writes,
                    identified: self.identified(i),
                    drive: c.drive,
                    target_rpm: c.wanted,
                    actual_rpm: self.fresh(&c.rpm_channel(), now),
                    duty: self.fresh(&c.duty_channel(), now),
                    commanded_duty: c.duty_cmd,
                    floor_duty: c.cfg.floor_duty,
                    start_duty: c.cfg.start_duty,
                    min_rpm: lo,
                    max_rpm: hi,
                    fallback: c.fallback.clone(),
                    note,
                }
            })
            .collect();
        let model = ModelInfo { loaded: self.model.is_some(), fan_identified: self.identified(0), pump_identified: self.identified(1), error: self.model_error.clone() };
        let predicted = self.plan.as_ref().map(|(p, at)| {
            Predicted { horizon_s: self.cfg.horizon_secs, water: self.shown, raw: self.shown_raw, correction: self.corr.shown().into_iter().map(|s| Correction { horizon_s: s.h, bias: s.bias, scale: s.scale, delta: s.delta, updates: s.updates, acting: s.acting, drift: s.drift, kappa: s.kappa }).collect(), water_limit: p.limit, feasible: p.feasible, age_ms: now - at }
        });
        let step = self.test.as_ref().map(|t| StepStatus { id: format!("d5.{}", self.chans[t.chan].spec.name), phase: t.idx as u32 + 1, phases: t.steps.len() as u32, duty: self.step_duty(t, now), overridden: self.step_overridden(t, now), left_s: ((t.steps[t.idx][1] * 1000.0 - (now - t.since) as f64) / 1000.0).max(0.0) as u32 });
        let limits = vec![
            Limit { channel: self.cfg.water_channel.clone(), low: None, high: Some(self.cfg.water_limit), plan: Some(self.cfg.target), top: Some(self.cfg.water_top_limit) },
            Limit { channel: self.chans[1].rpm_channel(), low: Some(self.chans[1].cfg.alarm_rpm), high: None, plan: None, top: None },
        ];
        Status { controls, alarms: self.alarms.clone(), limits, model, predicted, step, target: self.cfg.target, target_min: self.cfg.target_min, target_max: self.cfg.target_max }
    }
}

#[path = "bound.rs"]
mod bound;

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;
