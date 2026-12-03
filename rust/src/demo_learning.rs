//! Conservative, auditable setup filter learned from closed Demo trades.
use rust_decimal::Decimal;

pub const WARMUP_TRADES: usize = 30;
pub const MIN_LEAF_TRADES: usize = 10;

#[derive(Debug, Clone)]
pub struct Sample {
    pub adx_4h: Decimal,
    pub trend_gap_pct: Decimal,
    pub pullback_atr: Decimal,
    pub net_r: Decimal,
}

#[derive(Debug, Clone, Copy)]
pub struct Features {
    pub adx_4h: Decimal,
    pub trend_gap_pct: Decimal,
    pub pullback_atr: Decimal,
}

#[derive(Debug, Clone)]
pub struct Learner {
    pub samples: usize,
    pub split: Option<(u8, Decimal, bool)>,
    pub mean_net_r: Decimal,
}

impl Learner {
    pub fn train(samples: &[Sample]) -> Self {
        let mean = if samples.is_empty() {
            Decimal::ZERO
        } else {
            samples.iter().map(|s| s.net_r).sum::<Decimal>() / Decimal::from(samples.len())
        };
        // Fit one bounded CART split. Candidate thresholds are quantiles, and a
        // branch is blocked only after enough closed trades show materially bad net R.
        let mut best: Option<(Decimal, u8, Decimal, bool)> = None;
        if samples.len() >= WARMUP_TRADES {
            for feature in 0..3 {
                let mut values: Vec<_> = samples.iter().map(|s| value(s, feature)).collect();
                values.sort();
                for q in [20usize, 40, 60, 80] {
                    let i = (values.len() * q / 100).min(values.len() - 1);
                    let threshold = values[i];
                    for reject_low in [true, false] {
                        let leaf: Vec<_> = samples
                            .iter()
                            .filter(|s| (value(s, feature) <= threshold) == reject_low)
                            .collect();
                        if leaf.len() < MIN_LEAF_TRADES {
                            continue;
                        }
                        let expectancy = leaf.iter().map(|s| s.net_r).sum::<Decimal>()
                            / Decimal::from(leaf.len());
                        if expectancy < Decimal::new(-25, 2)
                            && best.as_ref().is_none_or(|(score, ..)| expectancy < *score)
                        {
                            best = Some((expectancy, feature, threshold, reject_low));
                        }
                    }
                }
            }
        }
        Self {
            samples: samples.len(),
            split: best.map(|(_, feature, threshold, reject_low)| (feature, threshold, reject_low)),
            mean_net_r: mean,
        }
    }
    pub fn allows(&self, f: Features) -> bool {
        self.split.is_none_or(|(feature, threshold, reject_low)| {
            (feature_value(f, feature) <= threshold) != reject_low
        })
    }
}

fn value(s: &Sample, feature: u8) -> Decimal {
    match feature {
        0 => s.adx_4h,
        1 => s.trend_gap_pct,
        _ => s.pullback_atr,
    }
}
fn feature_value(f: Features, feature: u8) -> Decimal {
    match feature {
        0 => f.adx_4h,
        1 => f.trend_gap_pct,
        _ => f.pullback_atr,
    }
}
