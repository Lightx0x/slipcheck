//! One check from start to finish: fetch the transaction, read the swap, price it.
//! Shared by the website and the CLI.

use crate::price::{CoinGecko, Reference, Step};
use crate::receipt::{self, Receipt};
use crate::{rpc, tx};
use std::time::{Duration, Instant};

pub enum Outcome {
    /// A swap, with its market comparison (or why there is none).
    Swap(Card),
    /// Read fine, but not a simple swap (a transfer, a loop, a failed transaction...).
    NotSwap(String),
    /// Couldn't read the transaction at all.
    Error(String),
}

pub struct Card {
    pub swap: tx::Swap,
    pub gave_symbol: String,
    pub got_symbol: String,
    pub market: Result<Market, String>,
    pub tx_time: Duration,
    pub price_time: Duration,
}

pub struct Market {
    pub receipt: Receipt,
    /// Human lines for the reference, e.g. "1 SOL = 66.895 USDC" or "1 JUP = $0.2171".
    pub lines: Vec<String>,
    /// Pools used, as (name, address), for verify links.
    pub pools: Vec<(String, String)>,
    pub step: Step,
    /// Seconds between the reference candle closing and the swap (the older of the two).
    pub age: i64,
    /// SOL's market price, when one leg is SOL: lets the network fee be shown in $.
    pub sol_usd: Option<f64>,
    /// The band's lowest and highest rate, as (base, low, high, quote): 1 base = low..high quote.
    pub range: Option<(String, f64, f64, String)>,
}

/// `input` is a signature, or (CLI only) a path to a saved getTransaction response.
pub async fn check(http: &reqwest::Client, cg: &CoinGecko, rpc_url: &str, input: &str) -> Outcome {
    let start = Instant::now();
    let body = if input.ends_with(".json") {
        match std::fs::read_to_string(input) {
            Ok(b) => b,
            Err(e) => return Outcome::Error(format!("can't read {input}: {e}")),
        }
    } else {
        match rpc::get_transaction(http, rpc_url, input).await {
            Ok(b) => b,
            Err(e) => return Outcome::Error(e),
        }
    };
    let tx_time = start.elapsed();
    let swap = match tx::parse(&body).map(|t| t.swap()) {
        Err(e) => return Outcome::Error(e),
        Ok(Err(reason)) => return Outcome::NotSwap(reason.to_string()),
        Ok(Ok(s)) => s,
    };
    let (market, gave_symbol, got_symbol) = market(cg, &swap).await;
    Outcome::Swap(Card { swap, gave_symbol, got_symbol, market, tx_time, price_time: start.elapsed() - tx_time })
}

async fn market(cg: &CoinGecko, swap: &tx::Swap) -> (Result<Market, String>, String, String) {
    let (gave, got, ts) = (swap.gave.ui(), swap.got.ui(), swap.block_time);
    let (mut gave_symbol, mut got_symbol) = (short_mint(&swap.gave.mint), short_mint(&swap.got.mint));
    // Both tokens trade in one deep pool: use its own exchange rate (one market, one band).
    if let Some((pool, gave_is_base)) = cg.shared_pool(&swap.gave.mint, &swap.got.mint, ts).await {
        if let (Ok(rate), Ok(usd), sol) = tokio::join!(cg.rate_before(pool, ts), cg.price_before(&swap.gave.mint, ts), sol_lookup(cg, swap)) {
            let (base, quote) = symbols(&rate.pool.name);
            (gave_symbol, got_symbol) = if gave_is_base { (base.clone(), quote.clone()) } else { (quote.clone(), base.clone()) };
            let receipt = receipt::pair_receipt(gave, gave_is_base, got, &rate, &usd);
            let low = rate.window.iter().map(|c| c.low).fold(f64::MAX, f64::min);
            let high = rate.window.iter().map(|c| c.high).fold(f64::MIN, f64::max);
            let m = Market {
                range: Some((base.clone(), low, high, quote.clone())),
                lines: vec![format!("1 {base} = {} {quote}", sig(rate.candle.close))],
                pools: vec![(rate.pool.name.clone(), rate.pool.address.clone())],
                step: rate.step,
                age: rate.age,
                sol_usd: sol_usd(swap, &receipt).or(sol),
                receipt,
            };
            return (Ok(m), gave_symbol, got_symbol);
        }
    }
    // Otherwise: each token's USD price from its own best pool.
    let (g, r, sol) = tokio::join!(cg.price_before(&swap.gave.mint, ts), cg.price_before(&swap.got.mint, ts), sol_lookup(cg, swap));
    if let Ok(g) = &g {
        gave_symbol = own_symbol(g);
    }
    if let Ok(r) = &r {
        got_symbol = own_symbol(r);
    }
    let (g, r) = match (g, r) {
        (Ok(g), Ok(r)) => (g, r),
        (Err(e), _) | (_, Err(e)) => return (Err(e), gave_symbol, got_symbol),
    };
    let receipt = receipt::receipt(gave, &g, got, &r);
    let mut pools = vec![(g.pool.name.clone(), g.pool.address.clone())];
    if r.pool.address != g.pool.address {
        pools.push((r.pool.name.clone(), r.pool.address.clone()));
    }
    let range = receipt::rate_range(&g, &r).map(|(low, high)| (gave_symbol.clone(), low, high, got_symbol.clone()));
    let m = Market {
        range,
        lines: vec![format!("1 {gave_symbol} = ${}", sig(g.candle.close)), format!("1 {got_symbol} = ${}", sig(r.candle.close))],
        pools,
        step: if g.step == Step::Minute || r.step == Step::Minute { Step::Minute } else { Step::Second },
        age: g.age.max(r.age),
        sol_usd: sol_usd(swap, &receipt).or(sol),
        receipt,
    };
    (Ok(m), gave_symbol, got_symbol)
}

/// SOL's price just before the swap when neither leg is SOL (e.g. USDC -> JUP), so the network
/// fee and the total can still be shown in $. Runs alongside the token prices.
async fn sol_lookup(cg: &CoinGecko, swap: &tx::Swap) -> Option<f64> {
    if swap.gave.mint == tx::WSOL || swap.got.mint == tx::WSOL {
        return None;
    }
    cg.price_before(tx::WSOL, swap.block_time).await.ok().map(|r| r.candle.close)
}

/// SOL's market price, from whichever leg is SOL (both legs are valued at market).
fn sol_usd(swap: &tx::Swap, r: &Receipt) -> Option<f64> {
    if swap.gave.mint == tx::WSOL {
        Some(r.gave_usd / swap.gave.ui())
    } else if swap.got.mint == tx::WSOL {
        Some(r.got_usd / swap.got.ui())
    } else {
        None
    }
}

/// "JUP / SOL" -> ("JUP", "SOL"). Pool names come from CoinGecko; fall back to the whole name.
fn symbols(pool_name: &str) -> (String, String) {
    let mut parts = pool_name.split(" / ").map(|s| s.split_whitespace().next().unwrap_or(s).to_string());
    let base = parts.next().unwrap_or_default();
    let quote = parts.next().unwrap_or_else(|| base.clone());
    (base, quote)
}

/// The symbol of the token a USD reference prices (its side of the pool).
fn own_symbol(r: &Reference) -> String {
    let (base, quote) = symbols(&r.pool.name);
    if r.pool.side == "base" { base } else { quote }
}

fn short_mint(mint: &str) -> String {
    format!("{}…", &mint[..4.min(mint.len())])
}

/// Six significant digits: 66.8951, 0.217106, 14.2076.
pub fn sig(x: f64) -> String {
    if x == 0.0 || !x.is_finite() {
        return x.to_string();
    }
    let decimals = (5 - x.abs().log10().floor() as i32).clamp(0, 12) as usize;
    format!("{x:.decimals$}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbols_come_from_the_pool_name() {
        assert_eq!(symbols("JUP / SOL"), ("JUP".into(), "SOL".into()));
        assert_eq!(symbols("SOL / USDC 0.04%"), ("SOL".into(), "USDC".into()));
    }

    #[test]
    fn prices_read_naturally() {
        assert_eq!(sig(66.89508213469949), "66.8951");
        assert_eq!(sig(0.21925217813283504), "0.219252");
        assert_eq!(sig(0.00156246778438779), "0.00156247");
    }
}
