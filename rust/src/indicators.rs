//! Deterministic indicators over confirmed OKX candles.

use rust_decimal::Decimal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candle {
    pub timestamp_ms: i64,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub confirmed: bool,
}

pub fn ema(values: &[Decimal], period: usize) -> Vec<Option<Decimal>> {
    let mut result = vec![None; values.len()];
    if period == 0 || values.len() < period {
        return result;
    }
    let divisor = Decimal::from(period);
    let mut average = values[..period].iter().copied().sum::<Decimal>() / divisor;
    result[period - 1] = Some(average);
    let multiplier = Decimal::from(2u32) / Decimal::from(period + 1);
    for index in period..values.len() {
        average = values[index] * multiplier + average * (Decimal::ONE - multiplier);
        result[index] = Some(average);
    }
    result
}

pub fn atr(candles: &[Candle], period: usize) -> Vec<Option<Decimal>> {
    let mut result = vec![None; candles.len()];
    if period == 0 || candles.len() <= period {
        return result;
    }
    let ranges = true_ranges(candles);
    // The first true range has no prior close; seed from TR[1..=period].
    let mut value = ranges[1..=period].iter().copied().sum::<Decimal>() / Decimal::from(period);
    result[period] = Some(value);
    for index in period + 1..candles.len() {
        value = (value * Decimal::from(period - 1) + ranges[index]) / Decimal::from(period);
        result[index] = Some(value);
    }
    result
}

pub fn adx(candles: &[Candle], period: usize) -> Vec<Option<Decimal>> {
    let mut result = vec![None; candles.len()];
    if period == 0 || candles.len() < period.saturating_mul(2) + 1 {
        return result;
    }

    let ranges = true_ranges(candles);
    let mut positive = vec![Decimal::ZERO; candles.len()];
    let mut negative = vec![Decimal::ZERO; candles.len()];
    for index in 1..candles.len() {
        let up = candles[index].high - candles[index - 1].high;
        let down = candles[index - 1].low - candles[index].low;
        if up > down && up > Decimal::ZERO {
            positive[index] = up;
        } else if down > up && down > Decimal::ZERO {
            negative[index] = down;
        }
    }

    let first = period;
    let last = candles.len();
    let mut smoothed_range = ranges[1..=period].iter().copied().sum::<Decimal>();
    let mut smoothed_positive = positive[1..=period].iter().copied().sum::<Decimal>();
    let mut smoothed_negative = negative[1..=period].iter().copied().sum::<Decimal>();
    let mut dx_values = vec![None; candles.len()];

    for index in first..last {
        if index > first {
            smoothed_range =
                smoothed_range - smoothed_range / Decimal::from(period) + ranges[index];
            smoothed_positive =
                smoothed_positive - smoothed_positive / Decimal::from(period) + positive[index];
            smoothed_negative =
                smoothed_negative - smoothed_negative / Decimal::from(period) + negative[index];
        }
        if smoothed_range <= Decimal::ZERO {
            continue;
        }
        let positive_di = smoothed_positive * Decimal::from(100u32) / smoothed_range;
        let negative_di = smoothed_negative * Decimal::from(100u32) / smoothed_range;
        let denominator = positive_di + negative_di;
        if denominator > Decimal::ZERO {
            dx_values[index] =
                Some((positive_di - negative_di).abs() * Decimal::from(100u32) / denominator);
        }
    }

    let first_adx_index = period * 2 - 1;
    let initial = (period..=first_adx_index)
        .map(|index| dx_values[index])
        .collect::<Option<Vec<_>>>();
    let Some(initial) = initial else {
        return result;
    };
    let mut value = initial.iter().copied().sum::<Decimal>() / Decimal::from(period);
    result[first_adx_index] = Some(value);
    for index in first_adx_index + 1..candles.len() {
        let Some(dx) = dx_values[index] else {
            continue;
        };
        value = (value * Decimal::from(period - 1) + dx) / Decimal::from(period);
        result[index] = Some(value);
    }
    result
}

fn true_ranges(candles: &[Candle]) -> Vec<Decimal> {
    let mut result = Vec::with_capacity(candles.len());
    for (index, candle) in candles.iter().enumerate() {
        let range = if index == 0 {
            candle.high - candle.low
        } else {
            let previous = candles[index - 1].close;
            (candle.high - candle.low)
                .max((candle.high - previous).abs())
                .max((candle.low - previous).abs())
        };
        result.push(range.max(Decimal::ZERO));
    }
    result
}
