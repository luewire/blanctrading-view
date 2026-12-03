use rust_decimal::Decimal;
use thiserror::Error;

pub const HARD_MAX_LEVERAGE: u32 = 50;
fn hard_max_risk_per_signal() -> Decimal {
    Decimal::new(1, 2)
}
fn hard_max_open_risk() -> Decimal {
    Decimal::new(3, 2)
}
fn hard_max_daily_loss() -> Decimal {
    Decimal::new(3, 2)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RiskProfile {
    pub name: &'static str,
    pub risk_per_signal: Decimal,
    pub max_open_risk: Decimal,
    pub daily_loss_stop: Decimal,
    pub max_leverage: u32,
    pub scan_minutes: u16,
    pub partial_tp_r: Option<Decimal>,
    pub partial_fraction: Decimal,
    pub trail_atr_mult: Option<Decimal>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProfileError {
    #[error("risk profile exceeds a hard safety cap")]
    SafetyCap,
    #[error("scan interval must be at least five minutes")]
    ScanInterval,
    #[error("partial TP and trailing parameters are invalid")]
    ExitParameters,
}

pub fn aggressive() -> RiskProfile {
    RiskProfile {
        name: "aggressive",
        risk_per_signal: Decimal::new(1, 2),
        max_open_risk: Decimal::new(3, 2),
        daily_loss_stop: Decimal::new(3, 2),
        max_leverage: 50,
        scan_minutes: 15,
        partial_tp_r: Some(Decimal::ONE),
        partial_fraction: Decimal::new(5, 1),
        trail_atr_mult: Some(Decimal::new(15, 1)),
    }
}

pub fn conservative() -> RiskProfile {
    RiskProfile {
        name: "conservative",
        risk_per_signal: Decimal::new(5, 3),
        max_open_risk: Decimal::new(1, 2),
        daily_loss_stop: Decimal::new(1, 2),
        max_leverage: 20,
        scan_minutes: 60,
        partial_tp_r: None,
        partial_fraction: Decimal::ZERO,
        trail_atr_mult: None,
    }
}

impl RiskProfile {
    pub fn validate(self) -> Result<Self, ProfileError> {
        if self.risk_per_signal <= Decimal::ZERO
            || self.risk_per_signal > hard_max_risk_per_signal()
            || self.max_open_risk < self.risk_per_signal
            || self.max_open_risk > hard_max_open_risk()
            || self.daily_loss_stop <= Decimal::ZERO
            || self.daily_loss_stop > hard_max_daily_loss()
            || self.max_leverage == 0
            || self.max_leverage > HARD_MAX_LEVERAGE
        {
            return Err(ProfileError::SafetyCap);
        }
        if self.scan_minutes < 5 {
            return Err(ProfileError::ScanInterval);
        }
        if self.partial_tp_r.is_some_and(|r| r <= Decimal::ZERO)
            || (self.partial_tp_r.is_some()
                && (self.partial_fraction <= Decimal::ZERO
                    || self.partial_fraction >= Decimal::ONE))
            || self.trail_atr_mult.is_some_and(|m| m <= Decimal::ZERO)
        {
            return Err(ProfileError::ExitParameters);
        }
        Ok(self)
    }

    pub fn named(name: &str) -> Option<Self> {
        match name {
            "aggressive" => Some(aggressive()),
            "conservative" => Some(conservative()),
            _ => None,
        }
    }
}
