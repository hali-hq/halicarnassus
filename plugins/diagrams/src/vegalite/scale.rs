//! Scales: data values to positions. Continuous ones (linear, log, sqrt,
//! time) with nice domains and ticks; bands for categories.

use super::data::{Datum, civil, civil_ms};

/// The nearest "nice" step (1, 2 or 5 × a power of ten) to `raw`: the one
/// at or above it when `up`, else the closest.
pub fn nice_step(raw: f64, up: bool) -> f64 {
    if !raw.is_finite() || raw <= 0. {
        return 1.;
    }
    let power = 10f64.powf(raw.log10().floor());
    let frac = raw / power;
    let nice = if up {
        match frac {
            f if f <= 1. => 1.,
            f if f <= 2. => 2.,
            f if f <= 5. => 5.,
            _ => 10.,
        }
    } else {
        match frac {
            f if f < 1.5 => 1.,
            f if f < 3. => 2.,
            f if f < 7. => 5.,
            _ => 10.,
        }
    };
    nice * power
}

/// About `count` nice ticks from `lo` to `hi`, and their step.
pub fn linear_ticks(lo: f64, hi: f64, count: usize) -> (Vec<f64>, f64) {
    if !lo.is_finite() || !hi.is_finite() {
        return (Vec::new(), 1.);
    }
    if lo == hi {
        return (vec![lo], 1.);
    }
    let (lo, hi) = (lo.min(hi), lo.max(hi));
    let step = nice_step((hi - lo) / count.max(1) as f64, false);
    let first = (lo / step - 1e-9).ceil();
    let last = (hi / step + 1e-9).floor();
    let n = (last - first).clamp(0., 200.) as usize;
    let ticks = (0..=n)
        .map(|i| {
            let v = (first + i as f64) * step;
            // Rounded to the step's decimals, so 0.30000000000000004 is 0.3.
            let decimals = (-step.log10().floor()).clamp(0., 15.) as i32;
            let k = 10f64.powi(decimals);
            (v * k).round() / k
        })
        .collect();
    (ticks, step)
}

/// The domain widened to whole ticks.
pub fn nice_domain(lo: f64, hi: f64, count: usize) -> (f64, f64) {
    if !lo.is_finite() || !hi.is_finite() || lo >= hi {
        return (lo, hi);
    }
    let step = nice_step((hi - lo) / count.max(1) as f64, false);
    ((lo / step).floor() * step, (hi / step).ceil() * step)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Linear,
    Log,
    /// `pow` with this exponent (`sqrt` is 0.5).
    Pow(f64),
    Time,
}

/// A continuous scale: `domain` to `range`.
#[derive(Clone, Debug)]
pub struct Continuous {
    pub kind: Kind,
    pub domain: (f64, f64),
    pub range: (f32, f32),
}

impl Continuous {
    fn forward(&self, v: f64) -> f64 {
        match self.kind {
            Kind::Linear | Kind::Time => v,
            Kind::Log => {
                if v > 0. {
                    v.log10()
                } else {
                    f64::NAN
                }
            }
            Kind::Pow(e) => v.signum() * v.abs().powf(e),
        }
    }

    /// Where `v` lands: NaN for values it can't place (≤ 0 on a log scale).
    pub fn map(&self, v: f64) -> f32 {
        let (d0, d1) = (self.forward(self.domain.0), self.forward(self.domain.1));
        let t = if d1 == d0 { 0.5 } else { (self.forward(v) - d0) / (d1 - d0) };
        let (r0, r1) = self.range;
        (f64::from(r0) + t * f64::from(r1 - r0)) as f32
    }

    /// About `count` ticks, and the step between them (for labelling).
    pub fn ticks(&self, count: usize) -> (Vec<f64>, f64) {
        let (lo, hi) = (self.domain.0.min(self.domain.1), self.domain.0.max(self.domain.1));
        match self.kind {
            Kind::Log => log_ticks(lo, hi),
            Kind::Time => {
                let (ticks, step) = time_ticks(lo, hi, count);
                (ticks, step.approx_ms())
            }
            _ => linear_ticks(lo, hi, count),
        }
    }
}

/// Powers of ten from `lo` to `hi` (and 2× and 5× when there are few).
fn log_ticks(lo: f64, hi: f64) -> (Vec<f64>, f64) {
    if lo <= 0. || !lo.is_finite() || !hi.is_finite() {
        return (Vec::new(), 1.);
    }
    let (a, b) = (lo.log10().floor() as i32, hi.log10().ceil() as i32);
    let a = a.max(b - 40);
    let mut ticks = Vec::new();
    let few = b - a <= 3;
    for e in a..=b {
        let p = 10f64.powi(e);
        for m in if few { &[1., 2., 5.][..] } else { &[1.][..] } {
            let v = p * m;
            if v >= lo * (1. - 1e-9) && v <= hi * (1. + 1e-9) {
                ticks.push(v);
            }
        }
    }
    (ticks, 0.)
}

/// The domain widened to powers of ten.
pub fn nice_log(lo: f64, hi: f64) -> (f64, f64) {
    if lo <= 0. || hi <= 0. || !lo.is_finite() || !hi.is_finite() {
        return (lo, hi);
    }
    (10f64.powf(lo.log10().floor()), 10f64.powf(hi.log10().ceil()))
}

/// A time tick step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimeStep {
    Ms(f64),
    Months(i64),
    Years(i64),
}

impl TimeStep {
    pub fn approx_ms(self) -> f64 {
        match self {
            TimeStep::Ms(ms) => ms,
            TimeStep::Months(n) => n as f64 * 30.4 * 86_400_000.,
            TimeStep::Years(n) => n as f64 * 365.25 * 86_400_000.,
        }
    }
}

const SECOND: f64 = 1000.;
const MINUTE: f64 = 60. * SECOND;
const HOUR: f64 = 60. * MINUTE;
const DAY: f64 = 24. * HOUR;

/// About `count` ticks on whole calendar steps (seconds to years) from
/// `lo` to `hi`.
pub fn time_ticks(lo: f64, hi: f64, count: usize) -> (Vec<f64>, TimeStep) {
    if !lo.is_finite() || !hi.is_finite() || hi < lo {
        return (Vec::new(), TimeStep::Ms(DAY));
    }
    const STEPS: [TimeStep; 20] = [
        TimeStep::Ms(SECOND),
        TimeStep::Ms(5. * SECOND),
        TimeStep::Ms(15. * SECOND),
        TimeStep::Ms(30. * SECOND),
        TimeStep::Ms(MINUTE),
        TimeStep::Ms(5. * MINUTE),
        TimeStep::Ms(15. * MINUTE),
        TimeStep::Ms(30. * MINUTE),
        TimeStep::Ms(HOUR),
        TimeStep::Ms(3. * HOUR),
        TimeStep::Ms(6. * HOUR),
        TimeStep::Ms(12. * HOUR),
        TimeStep::Ms(DAY),
        TimeStep::Ms(2. * DAY),
        TimeStep::Ms(7. * DAY),
        TimeStep::Months(1),
        TimeStep::Months(3),
        TimeStep::Months(6),
        TimeStep::Years(1),
        TimeStep::Years(2),
    ];
    // Steps tried before giving up, however odd the domain.
    const MAX_STEPS: usize = 2000;
    let target = (hi - lo) / count.max(1) as f64;
    let step =
        STEPS.iter().copied().find(|s| s.approx_ms() >= target * 0.75).unwrap_or_else(|| {
            let years = nice_step(target / TimeStep::Years(1).approx_ms(), false).max(1.);
            TimeStep::Years(years as i64)
        });
    let mut ticks = Vec::new();
    match step {
        TimeStep::Ms(ms) if ms >= 7. * DAY => {
            // Sundays.
            let c = civil(lo);
            let mut t = civil_ms(c.year, c.month, c.day - c.weekday, 0, 0, 0, 0.);
            for _ in 0..MAX_STEPS {
                if t > hi || ticks.len() >= 200 {
                    break;
                }
                if t >= lo {
                    ticks.push(t);
                }
                t += ms;
            }
        }
        TimeStep::Ms(ms) => {
            let mut t = (lo / ms).ceil() * ms;
            for _ in 0..MAX_STEPS {
                if t > hi || ticks.len() >= 200 {
                    break;
                }
                ticks.push(t);
                t += ms;
            }
        }
        TimeStep::Months(n) => {
            let c = civil(lo);
            let mut m = (c.year * 12 + c.month - 1) / n * n;
            for _ in 0..MAX_STEPS {
                let t = civil_ms(m.div_euclid(12), m.rem_euclid(12) + 1, 1, 0, 0, 0, 0.);
                if t > hi || ticks.len() >= 200 {
                    break;
                }
                if t >= lo {
                    ticks.push(t);
                }
                m = m.saturating_add(n);
            }
        }
        TimeStep::Years(n) => {
            let n = n.max(1);
            let c = civil(lo);
            let mut y = c.year.div_euclid(n) * n;
            for _ in 0..MAX_STEPS {
                let t = civil_ms(y, 1, 1, 0, 0, 0, 0.);
                if t > hi || ticks.len() >= 200 {
                    break;
                }
                if t >= lo {
                    ticks.push(t);
                }
                y = y.saturating_add(n);
            }
        }
    }
    (ticks, step)
}

/// How time ticks `step` apart are labelled: the coarsest unit that tells
/// them apart, with the larger unit where it changes (`Jan 2024`, `Feb`…).
pub fn time_tick_labels(ticks: &[f64], step: TimeStep) -> Vec<String> {
    use super::format::time;
    let mut out = Vec::with_capacity(ticks.len());
    let mut last: Option<super::data::Civil> = None;
    for &t in ticks {
        let c = civil(t);
        let first = last.is_none();
        let new_year = last.is_none_or(|l| l.year != c.year);
        let new_day = last.is_none_or(|l| (l.year, l.month, l.day) != (c.year, c.month, c.day));
        let label = match step {
            TimeStep::Years(_) => time("%Y", t),
            TimeStep::Months(_) if new_year => time("%b %Y", t),
            TimeStep::Months(_) => time("%b", t),
            TimeStep::Ms(ms) if ms >= DAY => {
                if first || new_year {
                    time("%b %-d, %Y", t)
                } else {
                    time("%b %-d", t)
                }
            }
            TimeStep::Ms(ms) if ms >= MINUTE => {
                if new_day {
                    time("%b %-d %H:%M", t)
                } else {
                    time("%H:%M", t)
                }
            }
            TimeStep::Ms(_) => time("%H:%M:%S", t),
        };
        out.push(label);
        last = Some(c);
    }
    out
}

/// Categories in bands across a range: `step` apart, each `bandwidth`
/// wide, with `padding` (a fraction of the step) between and outside.
#[derive(Clone, Debug)]
pub struct Band {
    pub domain: Vec<Datum>,
    pub start: f32,
    pub step: f32,
    pub bandwidth: f32,
}

impl Band {
    pub fn new(
        domain: Vec<Datum>,
        range: (f32, f32),
        padding_inner: f32,
        padding_outer: f32,
    ) -> Band {
        let n = domain.len().max(1) as f32;
        let span = range.1 - range.0;
        let step = span / (n - padding_inner + 2. * padding_outer).max(0.01);
        Band {
            domain,
            start: range.0 + step * padding_outer,
            step,
            bandwidth: step * (1. - padding_inner),
        }
    }

    pub fn index(&self, v: &Datum) -> Option<usize> {
        // Domains are small (capped); a linear search keeps order free.
        self.domain.iter().position(|d| d == v)
    }

    /// The band's start.
    pub fn map(&self, v: &Datum) -> Option<f32> {
        self.index(v).map(|i| self.start + i as f32 * self.step)
    }

    /// The band's middle.
    pub fn center(&self, v: &Datum) -> Option<f32> {
        self.map(v).map(|x| x + self.bandwidth / 2.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vegalite::format::time;

    #[test]
    fn nice_steps_and_ticks() {
        assert_eq!(nice_step(0.7, true), 1.);
        assert_eq!(nice_step(13., true), 20.);
        assert_eq!(nice_step(13., false), 10.);
        assert_eq!(nice_step(0.034, false), 0.05);
        assert_eq!(linear_ticks(0., 100., 5), (vec![0., 20., 40., 60., 80., 100.], 20.));
        assert_eq!(linear_ticks(0.1, 0.9, 4).0, vec![0.2, 0.4, 0.6, 0.8]);
        assert_eq!(linear_ticks(-3., 7., 5).0, vec![-2., 0., 2., 4., 6.]);
        assert_eq!(linear_ticks(5., 5., 5).0, vec![5.]);
        assert!(linear_ticks(f64::NAN, 1., 5).0.is_empty());
        // Huge spans stay bounded.
        assert!(linear_ticks(-1e300, 1e300, 10_000).0.len() <= 201);
        assert_eq!(nice_domain(3., 97., 5), (0., 100.));
        assert_eq!(nice_domain(-12., 48., 5), (-20., 50.));
    }

    #[test]
    fn scales_map_into_their_range() {
        let s = Continuous { kind: Kind::Linear, domain: (0., 100.), range: (200., 0.) };
        assert_eq!(s.map(25.), 150.);
        let log = Continuous { kind: Kind::Log, domain: (1., 1000.), range: (0., 300.) };
        assert!((log.map(10.) - 100.).abs() < 1e-3);
        assert!(log.map(-1.).is_nan());
        assert_eq!(log.ticks(5).0, vec![1., 2., 5., 10., 20., 50., 100., 200., 500., 1000.]);
        assert_eq!(nice_log(3., 450.), (1., 1000.));
        let sqrt = Continuous { kind: Kind::Pow(0.5), domain: (0., 100.), range: (0., 10.) };
        assert!((sqrt.map(25.) - 5.).abs() < 1e-4);
        let flat = Continuous { kind: Kind::Linear, domain: (4., 4.), range: (0., 10.) };
        assert_eq!(flat.map(4.), 5.);
    }

    #[test]
    fn bands_split_the_range() {
        let domain = ["a", "b", "c", "d"].map(|s| Datum::Str(s.into())).to_vec();
        let b = Band::new(domain, (0., 400.), 0.2, 0.1);
        assert!((b.step - 400. / 4.).abs() < 1e-3);
        assert_eq!(b.map(&Datum::Str("a".into())), Some(10.));
        assert_eq!(b.center(&Datum::Str("b".into())), Some(150.));
        assert_eq!(b.map(&Datum::Str("z".into())), None);
        let empty = Band::new(Vec::new(), (0., 100.), 0.1, 0.1);
        assert!(empty.step.is_finite());
    }

    #[test]
    fn time_ticks_land_on_calendar_steps() {
        let lo = civil_ms(2024, 1, 15, 0, 0, 0, 0.);
        let hi = civil_ms(2024, 12, 20, 0, 0, 0, 0.);
        let (ticks, step) = time_ticks(lo, hi, 6);
        assert_eq!(step, TimeStep::Months(3));
        let labels = time_tick_labels(&ticks, step);
        assert_eq!(labels, ["Apr 2024", "Jul", "Oct"]);
        let (ticks, step) =
            time_ticks(civil_ms(2015, 1, 1, 0, 0, 0, 0.), civil_ms(2024, 1, 1, 0, 0, 0, 0.), 5);
        assert_eq!(step, TimeStep::Years(2));
        assert_eq!(time("%Y", ticks[0]), "2016");
        let (ticks, step) = time_ticks(lo, lo + 6. * HOUR, 6);
        assert_eq!(step, TimeStep::Ms(HOUR));
        assert_eq!(time_tick_labels(&ticks, step)[..2], ["Jan 15 00:00", "01:00"]);
        let (ticks, step) = time_ticks(lo, lo + 1e14, 8);
        assert!(matches!(step, TimeStep::Years(n) if n >= 100), "{step:?}");
        assert!(ticks.len() <= 200);
        let (ticks, _) = time_ticks(lo, lo + 10. * DAY, 6);
        assert!(ticks.iter().all(|t| t >= &lo));
        // Times far past the calendar's reach end without looping.
        assert!(time_ticks(1e300, 1e300 * 1.5, 5).0.len() <= 200);
        assert!(time_ticks(1e20, 2e20, 5).0.len() <= 200);
        assert!(time_ticks(-1e20, 1e20, 5).0.len() <= 200);
    }
}
