//! The receipt: what the swap was worth at market, what it cost, and whether that cost is
//! bigger than the market's own movement just before the swap.

use crate::price::Reference;

#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// Received less than market by more than the market moved.
    Cost,
    /// Received more than market by more than the market moved.
    Better,
    /// The difference is inside the market's own movement: no honest verdict.
    WithinNoise,
}

#[derive(Debug)]
pub struct Receipt {
    pub gave_usd: f64,
    pub got_usd: f64,
    /// Market value given minus market value received (positive = it cost you).
    pub cost_usd: f64,
    /// `cost_usd` as a percentage of what was given.
    pub cost_pct: f64,
    /// How far the two prices moved before the swap, in percent of what was given.
    pub band_pct: f64,
    pub verdict: Verdict,
}

/// `gave` and `got` are token amounts (already divided by decimals).
pub fn receipt(gave: f64, gave_ref: &Reference, got: f64, got_ref: &Reference) -> Receipt {
    let gave_usd = gave * gave_ref.candle.close;
    let got_usd = got * got_ref.candle.close;
    let cost_usd = gave_usd - got_usd;
    let cost_pct = cost_usd / gave_usd * 100.0;
    // Either price could have been anywhere in its band, so the uncertainties add up.
    let band_pct = (gave_ref.band + got_ref.band) * 100.0;
    let verdict = if cost_pct.abs() <= band_pct {
        Verdict::WithinNoise
    } else if cost_pct > 0.0 {
        Verdict::Cost
    } else {
        Verdict::Better
    };
    Receipt { gave_usd, got_usd, cost_usd, cost_pct, band_pct, verdict }
}

impl std::fmt::Display for Receipt {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (usd, pct, band) = (self.cost_usd.abs(), self.cost_pct.abs(), self.band_pct);
        match self.verdict {
            Verdict::Cost => write!(f, "this swap cost you ${usd:.4} ({pct:.2}%) versus the market price just before it"),
            Verdict::Better => write!(f, "you got ${usd:.4} ({pct:.2}%) more than the market price just before the swap"),
            Verdict::WithinNoise => write!(f, "the {pct:.2}% difference is within the market's own movement ({band:.2}%), so no cost can be shown"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::price::{Candle, Pool, Step};

    fn at(close: f64, band: f64) -> Reference {
        let pool = Pool { address: String::new(), name: String::new(), liquidity_usd: 0.0, side: "base", created_at: String::new() };
        let candle = Candle { t: 0, open: close, high: close, low: close, close, volume: 0.0 };
        Reference { pool, step: Step::Second, candle, age: 1, band }
    }

    #[test]
    fn a_wallet_fee_shows_as_a_cost() {
        // A real Phantom swap: 0.029904258 SOL at $66.94 for 1.983228 USDC at $1.0007.
        let r = receipt(0.029904258, &at(66.94, 0.0005), 1.983228, &at(1.0007, 0.0001));
        assert_eq!(r.verdict, Verdict::Cost);
        assert!((r.cost_pct - 0.86).abs() < 0.01, "{}", r.cost_pct);
    }

    #[test]
    fn a_small_difference_in_a_moving_market_gets_no_verdict() {
        let r = receipt(1.0, &at(100.0, 0.004), 99.8, &at(1.0, 0.0));
        assert_eq!(r.verdict, Verdict::WithinNoise); // 0.2% cost, market moved 0.4%
    }

    #[test]
    fn beating_the_market_by_more_than_the_noise_counts() {
        let r = receipt(1.0, &at(100.0, 0.001), 101.0, &at(1.0, 0.0));
        assert_eq!(r.verdict, Verdict::Better);
    }
}
