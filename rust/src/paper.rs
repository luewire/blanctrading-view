//! Deterministic state transitions for simulated paper positions.
//! This module never talks to an exchange trading endpoint.

use rust_decimal::Decimal;

use crate::profile::RiskProfile;
use crate::risk::{Side, default_fee_rate, default_slippage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradeStatus {
    Pending,
    Open,
    Closed,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaperEvent {
    Filled {
        fill_price: Decimal,
        fee_usd: Decimal,
    },
    PartialTakeProfit {
        pnl_usd: Decimal,
        daily_pnl_usd: Decimal,
    },
    DailyRollover {
        daily_pnl_usd: Decimal,
    },
    Closed {
        reason: &'static str,
        exit_price: Decimal,
        pnl_usd: Decimal,
        daily_pnl_usd: Decimal,
    },
    Expired,
}

#[derive(Debug, Clone)]
pub struct PaperTrade {
    pub id: String,
    pub instrument: String,
    pub side: Side,
    pub status: TradeStatus,
    pub entry_low: Decimal,
    pub entry_high: Decimal,
    pub entry_price: Option<Decimal>,
    pub stop_price: Decimal,
    pub initial_stop_price: Decimal,
    pub target_price: Decimal,
    pub liquidation_price: Option<Decimal>,
    pub size: Decimal,
    pub remaining_size: Decimal,
    pub unit_multiplier: Decimal,
    pub notional_usd: Decimal,
    pub simulated_leverage: u32,
    pub entry_fee_usd: Decimal,
    pub partial_pnl_usd: Decimal,
    pub partial_done: bool,
    pub best_price: Decimal,
    pub last_price: Decimal,
    pub day_mark: Decimal,
    pub day_mark_date: String,
}

impl PaperTrade {
    /// Advances one pending/open paper trade using a fresh observed market mark.
    /// The caller persists the returned state and sends Telegram only for the
    /// `Closed` event; `Filled` and partial exits remain paper-ledger events.
    pub fn observe(
        &mut self,
        price: Decimal,
        atr: Option<Decimal>,
        now_expired: bool,
        local_date: &str,
        profile: RiskProfile,
    ) -> Vec<PaperEvent> {
        let mut events = Vec::new();
        if price <= Decimal::ZERO
            || self.status == TradeStatus::Closed
            || self.status == TradeStatus::Expired
        {
            return events;
        }

        if self.status == TradeStatus::Pending {
            if now_expired {
                self.status = TradeStatus::Expired;
                self.last_price = price;
                events.push(PaperEvent::Expired);
                return events;
            }
            if price < self.entry_low || price > self.entry_high {
                self.last_price = price;
                return events;
            }
            let direction = direction(self.side);
            let fill = price * (Decimal::ONE + direction * default_slippage());
            if fill < self.entry_low || fill > self.entry_high {
                self.last_price = price;
                return events;
            }
            let fee = self.size * self.unit_multiplier * fill * default_fee_rate();
            self.entry_price = Some(fill);
            self.entry_fee_usd = fee;
            self.remaining_size = self.size;
            self.best_price = fill;
            self.day_mark = fill;
            self.last_price = price;
            self.status = TradeStatus::Open;
            self.day_mark_date = local_date.to_owned();
            events.push(PaperEvent::Filled {
                fill_price: fill,
                fee_usd: fee,
            });
            return events;
        }

        self.advance_open(price, atr, local_date, profile, &mut events);
        events
    }
}

fn direction(side: Side) -> Decimal {
    match side {
        Side::Long => Decimal::ONE,
        Side::Short => -Decimal::ONE,
    }
}

impl PaperTrade {
    fn advance_open(
        &mut self,
        price: Decimal,
        atr: Option<Decimal>,
        local_date: &str,
        profile: RiskProfile,
        events: &mut Vec<PaperEvent>,
    ) {
        let Some(entry) = self.entry_price else {
            return;
        };
        if self.day_mark_date != local_date {
            let direction = direction(self.side);
            let rollover_pnl =
                direction * (price - self.day_mark) * self.remaining_size * self.unit_multiplier;
            events.push(PaperEvent::DailyRollover {
                daily_pnl_usd: rollover_pnl,
            });
            self.day_mark = price;
            self.day_mark_date = local_date.to_owned();
        }
        let dir = direction(self.side);
        let liquidated = self.liquidation_price.is_some_and(|liq| match self.side {
            Side::Long => price <= liq,
            Side::Short => price >= liq,
        });
        let mut reason = if liquidated {
            Some("LIQUIDATION_ESTIMATE")
        } else if hit_stop(self.side, price, self.stop_price) {
            Some(if dir * (self.stop_price - entry) > Decimal::ZERO {
                "TRAIL"
            } else if self.stop_price == entry {
                "BREAK_EVEN"
            } else {
                "STOP"
            })
        } else {
            None
        };
        let mut exit_price = price;

        if reason.is_none() {
            let initial_risk = (entry - self.initial_stop_price).abs();
            if !self.partial_done
                && profile
                    .partial_tp_r
                    .is_some_and(|r| dir * (price - entry) >= initial_risk * r)
            {
                let r = profile.partial_tp_r.unwrap_or(Decimal::ONE);
                let partial_qty = self.size * profile.partial_fraction;
                let target = entry + dir * initial_risk * r;
                let fill = target * (Decimal::ONE - dir * default_slippage());
                let leg = dir * (fill - entry) * partial_qty * self.unit_multiplier
                    - fill * partial_qty * self.unit_multiplier * default_fee_rate();
                self.partial_pnl_usd += leg;
                self.remaining_size -= partial_qty;
                self.partial_done = true;
                self.stop_price = entry;
                events.push(PaperEvent::PartialTakeProfit {
                    pnl_usd: leg,
                    daily_pnl_usd: leg,
                });
            }

            if self.partial_done {
                self.best_price = match self.side {
                    Side::Long => self.best_price.max(price),
                    Side::Short => self.best_price.min(price),
                };
                if let (Some(multiplier), Some(current_atr)) = (profile.trail_atr_mult, atr) {
                    if current_atr > Decimal::ZERO {
                        let candidate = self.best_price - dir * multiplier * current_atr;
                        let candidate = match self.side {
                            Side::Long => candidate.max(entry),
                            Side::Short => candidate.min(entry),
                        };
                        if dir * (candidate - self.stop_price) > Decimal::ZERO {
                            self.stop_price = candidate;
                        }
                    }
                }
            }

            if hit_stop(self.side, price, self.stop_price) {
                reason = Some(if dir * (self.stop_price - entry) > Decimal::ZERO {
                    "TRAIL"
                } else if self.stop_price == entry {
                    "BREAK_EVEN"
                } else {
                    "STOP"
                });
            } else if match self.side {
                Side::Long => price >= self.target_price,
                Side::Short => price <= self.target_price,
            } {
                reason = Some("TP1");
                exit_price = self.target_price;
            }
        }

        self.last_price = price;
        if let Some(exit_reason) = reason {
            let exit_fill = exit_price * (Decimal::ONE - dir * default_slippage());
            let final_leg = dir * (exit_fill - entry) * self.remaining_size * self.unit_multiplier
                - exit_fill * self.remaining_size * self.unit_multiplier * default_fee_rate();
            let mut pnl = self.partial_pnl_usd + final_leg - self.entry_fee_usd;
            let margin = self.notional_usd / Decimal::from(self.simulated_leverage.max(1));
            let mut daily_exit_leg =
                dir * (exit_fill - self.day_mark) * self.remaining_size * self.unit_multiplier
                    - exit_fill * self.remaining_size * self.unit_multiplier * default_fee_rate();
            if pnl < -margin {
                let lifetime_before_exit = self.partial_pnl_usd - self.entry_fee_usd
                    + dir * (self.day_mark - entry) * self.remaining_size * self.unit_multiplier;
                pnl = -margin;
                daily_exit_leg = daily_exit_leg.max(-margin - lifetime_before_exit);
            }
            let daily_pnl_usd = daily_exit_leg;
            self.status = TradeStatus::Closed;
            self.remaining_size = Decimal::ZERO;
            events.push(PaperEvent::Closed {
                reason: exit_reason,
                exit_price: exit_fill,
                pnl_usd: pnl,
                daily_pnl_usd,
            });
        }
    }
}

fn hit_stop(side: Side, price: Decimal, stop: Decimal) -> bool {
    match side {
        Side::Long => price <= stop,
        Side::Short => price >= stop,
    }
}
