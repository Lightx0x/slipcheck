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
    let band_pct = ratio_band(gave_ref, got_ref) * 100.0;
    Receipt { gave_usd, got_usd, cost_usd, cost_pct, band_pct, verdict: verdict(cost_pct, band_pct) }
}

/// How much the exchange rate between the two tokens moved before the swap, as a share of
/// the rate used. Both USD prices often move together (JUP via JUP/SOL and USDC via SOL/USDC
/// both swing with SOL); that shared movement cancels in the rate, so adding the two bands
/// would overstate the noise (seen 4 Dec: 2.7% band on a quiet JUP swap). Each price is
/// carried forward from its last close, second by second over both windows.
fn ratio_band(a: &Reference, b: &Reference) -> f64 {
    let rate = a.candle.close / b.candle.close;
    // With a single moment there is no movement to measure: fall back to both bands added.
    match rate_range(a, b) {
        Some((low, high)) => (high - low) / rate,
        None => a.band + b.band,
    }
}

/// Lowest and highest exchange rate (a's price / b's price) over the window, from each moment
/// either price changed; None with fewer than two moments.
pub fn rate_range(a: &Reference, b: &Reference) -> Option<(f64, f64)> {
    let closes = |r: &Reference| -> Vec<(i64, f64)> { r.window.iter().map(|c| (c.t + r.step.secs(), c.close)).collect() };
    let (pa, pb) = (closes(a), closes(b));
    let at = |p: &[(i64, f64)], t: i64| p.iter().rev().find(|x| x.0 <= t).or(p.first()).map(|x| x.1);
    let mut times: Vec<i64> = pa.iter().chain(&pb).map(|x| x.0).collect();
    times.sort_unstable();
    times.dedup();
    let rates: Vec<f64> = times.iter().filter_map(|&t| Some(at(&pa, t)? / at(&pb, t)?)).collect();
    let (high, low) = rates.iter().fold((f64::MIN, f64::MAX), |(h, l), &r| (h.max(r), l.min(r)));
    (rates.len() >= 2).then_some((low, high))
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

/// When the two tokens share one pool, use that pool's own rate: one market, one band.
/// `rate` is the base token priced in the quote token; `gave_usd_ref` only sets the $ scale.
pub fn pair_receipt(gave: f64, gave_is_base: bool, got: f64, rate: &Reference, gave_usd_ref: &Reference) -> Receipt {
    let r = rate.candle.close;
    // What the market would have given for `gave`, in the received token.
    let market_got = if gave_is_base { gave * r } else { gave / r };
    let cost_pct = (market_got - got) / market_got * 100.0;
    let gave_usd = gave * gave_usd_ref.candle.close;
    let got_usd = gave_usd * got / market_got;
    let band_pct = rate.band * 100.0;
    Receipt { gave_usd, got_usd, cost_usd: gave_usd - got_usd, cost_pct, band_pct, verdict: verdict(cost_pct, band_pct) }
}

pub fn verdict(cost_pct: f64, band_pct: f64) -> Verdict {
    if cost_pct.abs() <= band_pct {
        Verdict::WithinNoise
    } else if cost_pct > 0.0 {
        Verdict::Cost
    } else {
        Verdict::Better
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::price::{Candle, Pool, Step};

    fn at(close: f64, band: f64) -> Reference {
        let pool = Pool { address: String::new(), name: String::new(), liquidity_usd: 0.0, side: "base", other: String::new(), created_at: String::new() };
        let candle = Candle { t: 0, open: close, high: close, low: close, close, volume: 0.0 };
        Reference { pool, step: Step::Second, candle, age: 1, band, window: vec![candle] }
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

    #[test]
    fn one_pool_rate_works_in_both_directions() {
        // SOL/USDC pool at 66.90 USDC per SOL; SOL is base.
        let (rate, sol_usd) = (at(66.90, 0.0002), at(66.94, 0.0002));
        let sell = pair_receipt(0.029904258, true, 1.983228, &rate, &sol_usd);
        assert!((sell.cost_pct - 0.87).abs() < 0.01, "{}", sell.cost_pct);
        assert_eq!(sell.verdict, Verdict::Cost);
        // Buying SOL with 2 USDC at the same rate: the market gives 2 / 66.90 = 0.029895 SOL.
        let buy = pair_receipt(2.0, false, 0.0296, &rate, &at(1.0, 0.0));
        assert!((buy.cost_pct - 0.99).abs() < 0.01, "{}", buy.cost_pct);
    }

    fn series(closes: &[(i64, f64)]) -> Reference {
        let mut r = at(closes.last().unwrap().1, 0.0);
        r.window = closes.iter().map(|&(t, c)| Candle { t, open: c, high: c, low: c, close: c, volume: 1.0 }).collect();
        r.candle = *r.window.last().unwrap();
        r
    }

    #[test]
    fn movement_both_prices_share_cancels_out() {
        // JUP and USDC both priced via SOL: both USD prices rise 10% together → the rate is flat.
        let jup = series(&[(0, 0.20), (5, 0.22)]);
        let usdc = series(&[(0, 1.00), (5, 1.10)]);
        assert!(ratio_band(&jup, &usdc) < 1e-9);
    }

    #[test]
    fn movement_of_one_price_counts() {
        let jup = series(&[(0, 0.20), (5, 0.21)]);
        let usdc = series(&[(0, 1.00), (3, 1.00)]);
        assert!((ratio_band(&jup, &usdc) - 0.01 / 0.21).abs() < 1e-9);
    }
}
