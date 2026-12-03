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
    pub threshold: Option<Decimal>,
    pub mean_net_r: Decimal,
}

impl Learner {
    pub fn train(samples: &[Sample]) -> Self {
        let mean = if samples.is_empty() {
            Decimal::ZERO
        } else {
            samples.iter().map(|s| s.net_r).sum::<Decimal>() / Decimal::from(samples.len())
        };
        // A deliberately simple decision stump: reject only a sufficiently sampled
        // low-ADX regime whose historical net expectancy is materially negative.
        let low: Vec<_> = samples
            .iter()
            .filter(|s| s.adx_4h < Decimal::from(35))
            .collect();
        let gate = (samples.len() >= WARMUP_TRADES
            && low.len() >= MIN_LEAF_TRADES
            && low.iter().map(|s| s.net_r).sum::<Decimal>() / Decimal::from(low.len())
                < Decimal::new(-25, 2))
        .then_some(Decimal::from(35));
        Self {
            samples: samples.len(),
            threshold: gate,
            mean_net_r: mean,
        }
    }
    pub fn allows(&self, f: Features) -> bool {
        self.threshold.is_none_or(|cut| f.adx_4h >= cut)
    }
}
