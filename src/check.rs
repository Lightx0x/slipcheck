//! One check from start to finish: fetch the transaction, read the swap, price it.
//! Shared by the website and the CLI.

use crate::price::{self, CoinGecko, Reference, Step};
use crate::receipt::{self, Receipt, Verdict};
use crate::{rpc, tx};
use futures_util::StreamExt;
use std::time::{Duration, Instant};

/// Wallet mode: the most recent swaps it checks, and how many pages of history it reads.
pub const WALLET_SWAPS: usize = 20;
const WALLET_PAGES: usize = 3;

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
    /// SOL's price just before the swap, when known: shows the fee in $ even if the swap can't be priced.
    pub sol_usd: Option<f64>,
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
    let (market, sol_usd, gave_symbol, got_symbol) = market(cg, &swap).await;
    Outcome::Swap(Card { swap, gave_symbol, got_symbol, market, sol_usd, tx_time, price_time: start.elapsed() - tx_time })
}

pub struct Wallet {
    /// The wallet's swaps, newest first, each with its market comparison (or why there is none).
    pub cards: Vec<Card>,
    /// Transactions read to find them.
    pub scanned: usize,
    pub fetch_time: Duration,
    pub price_time: Duration,
}

/// The wallet's most recent simple swaps since prices begin (it must have signed them), each
/// priced exactly like a single check. A few are priced at a time so the price API isn't flooded.
pub async fn wallet(http: &reqwest::Client, cg: &CoinGecko, rpc_url: &str, address: &str) -> Result<Wallet, String> {
    let start = Instant::now();
    let (mut swaps, mut scanned, mut page) = (Vec::new(), 0, None);
    for _ in 0..WALLET_PAGES {
        let body = rpc::wallet_page(http, rpc_url, address, price::HISTORY_START, page.as_deref()).await?;
        let (txs, next) = tx::parse_page(&body)?;
        for t in txs {
            scanned += 1;
            if t.signer() != address {
                continue; // tokens someone else sent: not this wallet's swap
            }
            if let Ok(s) = t.swap() {
                swaps.push(s);
            }
            if swaps.len() == WALLET_SWAPS {
                break;
            }
        }
        if swaps.len() == WALLET_SWAPS || next.is_none() {
            break;
        }
        page = next;
    }
    let fetch_time = start.elapsed();
    let cards = futures_util::stream::iter(swaps)
        .map(|swap| async move {
            let t = Instant::now();
            let (market, sol_usd, gave_symbol, got_symbol) = market(cg, &swap).await;
            Card { swap, gave_symbol, got_symbol, market, sol_usd, tx_time: Duration::ZERO, price_time: t.elapsed() }
        })
        .buffered(WALLET_SWAPS)
        .collect()
        .await;
    Ok(Wallet { cards, scanned, fetch_time, price_time: start.elapsed() - fetch_time })
}

/// A receipt's bottom line in $: the swap against the market, zero at a fair price (the
/// difference can't be told from normal movement). Fees are shown apart, never added in: they
/// pay for using Solana, not for the trade, and the app usually sets the priority part.
pub fn total_usd(m: &Market) -> f64 {
    if m.receipt.verdict == Verdict::WithinNoise { 0.0 } else { -m.receipt.cost_usd }
}

/// A fee in lamports as $, when SOL's price is known.
pub fn fee_usd(lamports: u64, sol_usd: Option<f64>) -> Option<f64> {
    sol_usd.map(|p| lamports as f64 / 1e9 * p)
}

pub struct Summary {
    pub priced: usize,
    pub worse: usize,
    pub better: usize,
    pub fair: usize,
    /// Sum of each priced receipt's total, and that as a % of everything given (big swaps weigh more).
    pub total_usd: f64,
    pub total_pct: f64,
    /// Network fees of every swap whose SOL price is known, in $ (shown apart from the total).
    pub fees_usd: f64,
    /// (index into the cards, its total $, its total %) for the worse-than-market swap that lost the most, if any.
    pub costliest: Option<(usize, f64, f64)>,
}

pub fn summary(cards: &[Card]) -> Summary {
    let mut s = Summary { priced: 0, worse: 0, better: 0, fair: 0, total_usd: 0.0, total_pct: 0.0, fees_usd: 0.0, costliest: None };
    let mut given = 0.0;
    for (i, c) in cards.iter().enumerate() {
        s.fees_usd += fee_usd(c.swap.fee_lamports, c.sol_usd).unwrap_or(0.0);
        let Ok(m) = &c.market else { continue };
        s.priced += 1;
        match m.receipt.verdict {
            Verdict::Cost => s.worse += 1,
            Verdict::Better => s.better += 1,
            Verdict::WithinNoise => s.fair += 1,
        }
        let t = total_usd(m);
        s.total_usd += t;
        given += m.receipt.gave_usd;
        if m.receipt.verdict == Verdict::Cost && s.costliest.is_none_or(|(_, worst, _)| t < worst) {
            s.costliest = Some((i, t, t / m.receipt.gave_usd * 100.0));
        }
    }
    if given > 0.0 {
        s.total_pct = s.total_usd / given * 100.0;
    }
    s
}

async fn market(cg: &CoinGecko, swap: &tx::Swap) -> (Result<Market, String>, Option<f64>, String, String) {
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
            let sol_usd = m.sol_usd;
            return (plausible(m), sol_usd, gave_symbol, got_symbol);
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
        (g, r) => {
            // Unpriced, but SOL's price may still be known (from a SOL leg that priced) for the fee.
            let leg = |p: &Result<Reference, String>, mint: &str| p.as_ref().ok().filter(|_| mint == tx::WSOL).map(|p| p.candle.close);
            let sol = leg(&g, &swap.gave.mint).or(leg(&r, &swap.got.mint)).or(sol);
            let e = g.err().or(r.err()).unwrap_or_default();
            return (Err(e), sol, gave_symbol, got_symbol);
        }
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
    let sol_usd = m.sol_usd;
    (plausible(m), sol_usd, gave_symbol, got_symbol)
}

/// Start of the reason when a swap is too small for its result to mean anything.
pub const TOO_SMALL: &str = "too small to check";
/// Start of the reason when the result is too far from the market to be one real swap.
pub const NOT_ONE_SWAP: &str = "doesn't look like one swap";

/// No verdict for results that can't be a real swap's. Under $0.01 given, a tip of a few
/// thousand lamports or one unit of rounding outweighs the swap. Beyond ±50% of the market
/// price a second before, no real swap gets double or loses half: Slipcheck has misread the
/// transaction (a bot's loop, a tip taken for the price) or the price is wrong.
fn plausible(m: Market) -> Result<Market, String> {
    let r = &m.receipt;
    if r.gave_usd < 0.01 {
        Err(format!("{TOO_SMALL}: worth ${:.6} at market", r.gave_usd))
    } else if r.cost_pct.abs() > 50.0 {
        Err(format!("{NOT_ONE_SWAP}: {:+.2}% from the market price", -r.cost_pct))
    } else {
        Ok(m)
    }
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

    fn card(cost_pct: f64, band_pct: f64, gave_usd: f64, sol_usd: Option<f64>) -> Card {
        let swap = tx::parse(&std::fs::read_to_string("tests/fixtures/own1.json").unwrap()).unwrap().swap().unwrap();
        let got_usd = gave_usd * (1.0 - cost_pct / 100.0);
        let receipt = Receipt { gave_usd, got_usd, cost_usd: gave_usd - got_usd, cost_pct, band_pct, verdict: receipt::verdict(cost_pct, band_pct) };
        let market = Market { receipt, lines: vec![], pools: vec![], step: Step::Second, age: 1, sol_usd, range: None };
        Card { swap, gave_symbol: "SOL".into(), got_symbol: "USDC".into(), sol_usd, market: Ok(market), tx_time: Duration::ZERO, price_time: Duration::ZERO }
    }

    #[test]
    fn dust_and_impossible_results_get_no_verdict() {
        let check = |cost, gave| plausible(card(cost, 0.1, gave, None).market.unwrap()).map(|_| ()).map_err(|e| e[..10].to_string());
        assert!(check(0.86, 2.0).is_ok()); // a Phantom swap
        assert!(check(-45.0, 2.0).is_ok()); // far off, but possible
        assert!(check(-387.0, 0.058).unwrap_err().starts_with("doesn't lo")); // a tip read as the price
        assert!(check(61.7, 2.0).unwrap_err().starts_with("doesn't lo"));
        assert!(check(0.5, 0.009).unwrap_err().starts_with("too small"));
    }

    #[test]
    fn wallet_total_adds_each_receipts_own_total() {
        // own1's fee is 46,162 lamports; at $100/SOL that's $0.0046162 per swap, shown apart.
        let fee = 46_162.0 / 1e9 * 100.0;
        let mut unpriced = card(0.0, 0.0, 0.0, None);
        unpriced.market = Err("no price".into());
        let cards = vec![
            card(1.0, 0.1, 100.0, Some(100.0)),  // worse: -$1 - fee
            card(-2.0, 0.5, 50.0, Some(100.0)),  // better: +$1 - fee
            card(0.2, 0.5, 200.0, Some(100.0)),  // fair: counts as zero
            unpriced,
        ];
        let s = summary(&cards);
        assert_eq!((s.priced, s.worse, s.better, s.fair), (3, 1, 1, 1));
        assert!(s.total_usd.abs() < 1e-9); // -$1 + $1 + 0: fees never added in
        assert!((s.fees_usd - 3.0 * fee).abs() < 1e-9); // the unpriced card has no SOL price
        assert!((s.total_pct - s.total_usd / 350.0 * 100.0).abs() < 1e-9);
        let (i, t, _) = s.costliest.unwrap();
        assert_eq!(i, 0);
        assert!((t + 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_fair_price_swap_is_never_the_costliest() {
        // Fair-price swaps only lose their fee; with no worse swap there's no costliest.
        let s = summary(&[card(0.2, 0.5, 200.0, Some(100.0)), card(-2.0, 0.5, 50.0, Some(100.0))]);
        assert!(s.costliest.is_none());
    }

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
