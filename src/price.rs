//! Market prices from CoinGecko's on-chain data: pick a pool, read its candles.

use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const BASE: &str = "https://pro-api.coingecko.com/api/v3/onchain/networks/solana";
/// Pools holding less than this are ignored: their "volume" is often wash trading.
const MIN_LIQUIDITY_USD: f64 = 10_000.0;
/// CoinGecko's Solana on-chain history starts here (1 May 2026): even pools from 2021
/// report this as `pool_created_at` and have no candles before it.
pub const HISTORY_START: i64 = 1_777_593_600;
/// A token is only priced from pools whose other side is one of these. A pool's USD
/// "liquidity" counts both sides, so a worthless token with a made-up price can make a
/// pool look like it holds billions (seen 3 Dec: "MONERO / SOL", $2.1B, created a day earlier).
/// A pool list stays good for this long: the busiest pool changes with trading, but slowly.
const POOL_TTL: Duration = Duration::from_secs(3_600);
/// A second candle older than this before the swap is too stale; fall back to minutes.
const MAX_SECOND_AGE: i64 = 60;
/// A minute candle older than this before the swap is too stale to judge the swap against.
const MAX_MINUTE_AGE: i64 = 120;
/// A shared pool is only used if it holds at least this share of the token's deepest pool:
/// a thin pool's rate can be minutes stale (seen 4 Dec: $67k JUP/USDC pool, 334 s old).
const SHARED_MIN_SHARE: f64 = 0.5;
/// The deep SOL/USDC pool (Orca). Known ahead, so SOL and USDC never wait on the pool-list
/// call, the slowest and least predictable one (7–16 s spikes seen 4 Dec).
const SOL_USDC: &str = "Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE";
const BOTH: [(Step, u32, i64); 2] = [(Step::Second, 120, MAX_SECOND_AGE), (Step::Minute, 10, MAX_MINUTE_AGE)];
const ANCHORS: [&str; 3] = [
    "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v", // USDC
    "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB", // USDT
    crate::tx::WSOL,
];

pub struct CoinGecko {
    http: reqwest::Client,
    key: String,
    /// Ranked pools per token mint (page 1 of the API's list), with when they were fetched.
    pools_cache: Mutex<HashMap<String, (Instant, Vec<Pool>)>>,
}

/// Candle length. Second candles give the sharpest reference; minutes are the fallback.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Second,
    Minute,
}

impl Step {
    pub fn secs(self) -> i64 {
        match self {
            Step::Second => 1,
            Step::Minute => 60,
        }
    }
    fn path(self) -> &'static str {
        match self {
            Step::Second => "second",
            Step::Minute => "minute",
        }
    }
    /// How far back the noise band looks, in seconds. Short: the reference is seconds old,
    /// so a whole minute's movement overstates the uncertainty (4 Dec test set).
    pub fn window(self) -> i64 {
        match self {
            Step::Second => 15,
            Step::Minute => 120,
        }
    }
}

/// The market price just before a swap, and the market's movement leading up to it.
#[derive(Debug, Clone)]
pub struct Reference {
    pub pool: Pool,
    pub step: Step,
    /// The last candle that fully closed before the swap's block time.
    pub candle: Candle,
    /// Seconds between that candle closing and the swap.
    pub age: i64,
    /// Highest high minus lowest low over the window before the swap, as a share of the close.
    pub band: f64,
    /// The candles in that window, oldest first (always includes `candle`), so two prices can
    /// be compared second by second.
    pub window: Vec<Candle>,
}

/// The pool a token is priced from, and which side of it the token is on.
#[derive(Debug, Clone)]
pub struct Pool {
    pub address: String,
    pub name: String,
    pub liquidity_usd: f64,
    pub side: &'static str, // "base" or "quote"
    /// Mint of the token on the other side of the pool (always an anchor).
    pub other: String,
    pub created_at: String, // RFC 3339, e.g. "2026-05-01T00:00:06Z"
}

/// One OHLCV candle: start time (unix seconds), open, high, low, close in USD, volume.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candle {
    pub t: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

impl CoinGecko {
    pub fn new(http: reqwest::Client, key: String) -> Self {
        Self { http, key, pools_cache: Mutex::new(HashMap::new()) }
    }

    async fn get(&self, url: &str) -> Result<Value, String> {
        let start = Instant::now();
        let res = self.http.get(url).header("x-cg-pro-api-key", &self.key).send().await.map_err(|e| format!("CoinGecko unreachable: {}", e.without_url()))?;
        let (status, waited) = (res.status(), start.elapsed());
        let body: Value = res.json().await.map_err(|e| format!("unreadable CoinGecko response: {}", e.without_url()))?;
        // Per-call timing on stderr: time to first byte, then time to read the body.
        let path = url.trim_start_matches(BASE).split('?').next().unwrap_or("");
        eprintln!("      cg {:>5}ms +{:>4}ms body · {} {}", waited.as_millis(), (start.elapsed() - waited).as_millis(), status.as_u16(), path);
        if !status.is_success() {
            return Err(format!("CoinGecko {status}: {body}"));
        }
        Ok(body)
    }

    /// Pools with real liquidity that already existed at `ts`, best first (see `rank_pools`).
    /// Page 1 is cached per token for an hour; older swaps may need pages 2 and 3.
    pub async fn pools(&self, mint: &str, ts: i64) -> Result<Vec<Pool>, String> {
        let before = iso(ts);
        let existed = |pools: Vec<Pool>| -> Vec<Pool> { pools.into_iter().filter(|p| p.created_at.as_str() < before.as_str()).collect() };
        let cached = self.pools_cache.lock().unwrap().get(mint).filter(|(at, _)| at.elapsed() < POOL_TTL).map(|(_, p)| p.clone());
        let first = match cached {
            Some(p) => p,
            None => {
                let p = rank_pools(&self.get(&format!("{BASE}/tokens/{mint}/pools?sort=h24_volume_usd_desc&page=1")).await?, mint);
                self.pools_cache.lock().unwrap().insert(mint.to_string(), (Instant::now(), p.clone()));
                p
            }
        };
        let pools = existed(first);
        if !pools.is_empty() {
            return Ok(pools);
        }
        for page in 2..=3 {
            let body = self.get(&format!("{BASE}/tokens/{mint}/pools?sort=h24_volume_usd_desc&page={page}")).await?;
            let pools = existed(rank_pools(&body, mint));
            if !pools.is_empty() {
                return Ok(pools);
            }
            if body["data"].as_array().map_or(true, |d| d.is_empty()) {
                break;
            }
        }
        Err(format!("no pool with at least ${MIN_LIQUIDITY_USD} liquidity existed for {mint} at {before}"))
    }

    /// Candles for one side of `pool` up to `before` (unix seconds), newest first, priced in
    /// `currency`: "usd", or "token" for the pool's own rate (the base token priced in the quote).
    pub async fn candles(&self, pool: &Pool, side: &str, currency: &str, step: Step, before: i64, limit: u32) -> Result<Vec<Candle>, String> {
        let url = format!(
            "{BASE}/pools/{}/ohlcv/{}?aggregate=1&before_timestamp={before}&limit={limit}&currency={currency}&token={side}",
            pool.address, step.path()
        );
        parse_candles(&self.get(&url).await?)
    }

    /// The market price in USD just before `ts`, from the best of the top 3 ranked pools
    /// that has a recent candle (an older swap may predate today's best pool).
    pub async fn price_before(&self, mint: &str, ts: i64) -> Result<Reference, String> {
        self.usd_before(mint, ts).await.map(|r| peg(mint, r))
    }

    async fn usd_before(&self, mint: &str, ts: i64) -> Result<Reference, String> {
        if ts < HISTORY_START {
            return Err(format!("CoinGecko's on-chain prices start on {}, and this swap is older", &iso(HISTORY_START)[..10]));
        }
        let mut tried = Vec::new();
        if let Some(pool) = known_pool(mint).filter(|p| p.created_at < iso(ts)) {
            match self.reference_in(pool.clone(), pool.side, "usd", ts, &BOTH).await {
                Ok(r) => return Ok(r),
                Err(e) => tried.push(e),
            }
        }
        // The top 3 pools are asked at the same time, and their answers read in rank order: the
        // best-ranked pool with a recent price wins (the same result as asking them in turn), and
        // the rest are dropped unanswered once it has, so no one waits on a slower pool.
        let asks = self.pools(mint, ts).await?.into_iter().take(3).map(|pool| {
            let side = pool.side;
            self.reference_in(pool, side, "usd", ts, &BOTH)
        });
        let mut answers = futures_util::stream::iter(asks).buffered(3);
        while let Some(result) = answers.next().await {
            match result {
                Ok(r) => return Ok(r),
                Err(e) => tried.push(e),
            }
        }
        Err(format!("no recent price before the swap for {mint} ({})", tried.join("; ")))
    }

    /// The pool's own exchange rate just before `ts`: its base token priced in its quote token.
    /// Second candles only: a shared pool is only worth using while its rate is fresh.
    pub async fn rate_before(&self, pool: Pool, ts: i64) -> Result<Reference, String> {
        self.reference_in(pool, "base", "token", ts, &BOTH[..1]).await
    }

    /// When the two tokens trade directly against each other, the pool that pairs them (if it
    /// existed at `ts` and is deep enough), and whether `a` is its base token.
    pub async fn shared_pool(&self, a: &str, b: &str, ts: i64) -> Option<(Pool, bool)> {
        if let (Some(p), Some(_)) = (known_pool(a), known_pool(b)) {
            let a_is_base = p.side == "base";
            return Some((p, a_is_base));
        }
        for (x, y) in [(a, b), (b, a)] {
            // x's ranked pools only pair x with anchors, so y must be one to be found there.
            if !ANCHORS.contains(&y) {
                continue;
            }
            let Ok(pools) = self.pools(x, ts).await else { continue };
            let deepest = pools.iter().map(|p| p.liquidity_usd).fold(0.0, f64::max);
            if let Some(p) = pools.into_iter().find(|p| p.other == y && p.liquidity_usd >= deepest * SHARED_MIN_SHARE) {
                // `p.side` is x's side; we need a's.
                let a_is_base = (p.side == "base") == (x == a);
                return Some((p, a_is_base));
            }
        }
        None
    }

    /// The last candle that closed before the swap, trying each (step, limit, max age) in turn:
    /// seconds first, then minutes if the pool hadn't traded in the last minute.
    async fn reference_in(&self, pool: Pool, side: &str, currency: &str, ts: i64, steps: &[(Step, u32, i64)]) -> Result<Reference, String> {
        let mut tried = Vec::new();
        for &(step, limit, max_age) in steps {
            match self.candles(&pool, side, currency, step, ts, limit).await {
                Ok(candles) => match reference(&candles, step, ts, max_age) {
                    Some((candle, age, band, window)) => return Ok(Reference { pool, step, candle, age, band, window }),
                    None => tried.push(format!("{} {}: no candle within {max_age}s", pool.name, step.path())),
                },
                Err(e) => tried.push(format!("{} {}: {e}", pool.name, step.path())),
            }
        }
        Err(tried.join("; "))
    }
}

/// From candles (any order), the last one that closed at or before `ts`, how long before `ts`
/// it closed, the noise band (highest high - lowest low over the window before `ts`, as a
/// share of that close) and the window's candles, oldest first. Candles that end after `ts`
/// could contain the swap itself, so they never count.
pub fn reference(candles: &[Candle], step: Step, ts: i64, max_age: i64) -> Option<(Candle, i64, f64, Vec<Candle>)> {
    let closed = |c: &&Candle| c.t + step.secs() <= ts;
    let last = *candles.iter().filter(closed).max_by_key(|c| c.t)?;
    let age = ts - (last.t + step.secs());
    if age > max_age || last.close <= 0.0 {
        return None;
    }
    let from = (ts - step.window()).min(last.t);
    let mut window: Vec<Candle> = candles.iter().filter(closed).filter(|c| c.t >= from).copied().collect();
    window.sort_by_key(|c| c.t);
    let high = window.iter().map(|c| c.high).fold(f64::MIN, f64::max);
    let low = window.iter().map(|c| c.low).fold(f64::MAX, f64::min);
    Some((last, age, (high - low) / last.close, window))
}

/// USDC and USDT count as exactly $1 while their pool price is within this of $1. Their
/// on-chain USD price is derived through SOL and carries SOL's moves (seen 4 Dec: USDC at
/// $1.0034, moving 0.8% in 15 s); a real depeg beyond this still shows.
const PEG_TOLERANCE: f64 = 0.02;

/// A stablecoin's reference set to $1 with no movement, unless it has really left its peg.
fn peg(mint: &str, mut r: Reference) -> Reference {
    if ANCHORS[..2].contains(&mint) && (r.candle.close - 1.0).abs() <= PEG_TOLERANCE {
        for c in r.window.iter_mut().chain(std::iter::once(&mut r.candle)) {
            (c.open, c.high, c.low, c.close) = (1.0, 1.0, 1.0, 1.0);
        }
        r.band = 0.0;
    }
    r
}

/// SOL's or USDC's side of the known SOL/USDC pool.
fn known_pool(mint: &str) -> Option<Pool> {
    let (side, other) = match mint {
        m if m == crate::tx::WSOL => ("base", ANCHORS[0]),
        m if m == ANCHORS[0] => ("quote", crate::tx::WSOL),
        _ => return None,
    };
    Some(Pool {
        address: SOL_USDC.to_string(),
        name: "SOL / USDC".to_string(),
        liquidity_usd: 0.0, // not fetched; 0 means unknown
        side,
        other: other.to_string(),
        created_at: "2026-05-01T00:00:06Z".to_string(),
    })
}

/// Pools above the liquidity floor whose other side is an anchor (SOL, USDC, USDT), in the
/// API's order (busiest first). Today's best pool may not have existed at an older swap's
/// time, so callers fall back down this list.
pub fn rank_pools(body: &Value, mint: &str) -> Vec<Pool> {
    let id = format!("solana_{mint}");
    let Some(list) = body["data"].as_array() else { return Vec::new() };
    list.iter().filter_map(|p| {
        let a = &p["attributes"];
        let liquidity_usd: f64 = a["reserve_in_usd"].as_str()?.parse().ok()?;
        if liquidity_usd < MIN_LIQUIDITY_USD {
            return None;
        }
        let rel = &p["relationships"];
        let (side, other) = if rel["base_token"]["data"]["id"] == id.as_str() { ("base", "quote_token") } else { ("quote", "base_token") };
        let other_mint = rel[other]["data"]["id"].as_str()?.trim_start_matches("solana_");
        if !ANCHORS.contains(&other_mint) {
            return None;
        }
        Some(Pool {
            other: other_mint.to_string(),
            address: a["address"].as_str()?.to_string(),
            name: a["name"].as_str().unwrap_or("").to_string(),
            liquidity_usd,
            side,
            created_at: a["pool_created_at"].as_str().unwrap_or("").to_string(),
        })
    }).collect()
}

/// Unix seconds → "YYYY-MM-DDTHH:MM:SSZ", so it compares as text with `pool_created_at`.
pub fn iso(ts: i64) -> String {
    let (days, secs) = (ts.div_euclid(86_400), ts.rem_euclid(86_400));
    // Days since 1970-01-01 → civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", secs / 3_600, secs / 60 % 60, secs % 60)
}

pub fn parse_candles(body: &Value) -> Result<Vec<Candle>, String> {
    #[derive(Deserialize)]
    struct Row(i64, f64, f64, f64, f64, f64);
    let rows: Vec<Row> = serde_json::from_value(body["data"]["attributes"]["ohlcv_list"].clone())
        .map_err(|e| format!("unexpected candle response ({e}): {body}"))?;
    Ok(rows.into_iter().map(|Row(t, open, high, low, close, volume)| Candle { t, open, high, low, close, volume }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pool(addr: &str, base: &str, quote: &str, liquidity: &str) -> Value {
        json!({
            "attributes": {"address": addr, "name": addr, "reserve_in_usd": liquidity},
            "relationships": {"base_token": {"data": {"id": format!("solana_{base}")}},
                              "quote_token": {"data": {"id": format!("solana_{quote}")}}}
        })
    }

    #[test]
    fn only_real_liquidity_against_an_anchor_counts() {
        // Sorted by volume, like the API. Shapes from the 2 and 3 Dec tests.
        let body = json!({"data": [
            pool("wash", "AGORA", crate::tx::WSOL, "0.001472061439"),       // near-zero liquidity
            pool("fake", "MONERO", crate::tx::WSOL, "2113952009"),          // "$2.1B", fake-priced token
            pool("sol-usdc", crate::tx::WSOL, "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v", "19113990.6524"),
        ]});
        let p = rank_pools(&body, crate::tx::WSOL);
        assert_eq!(p.iter().map(|p| p.address.as_str()).collect::<Vec<_>>(), ["sol-usdc"]);
        assert_eq!(p[0].side, "base");
    }

    #[test]
    fn knows_when_the_token_is_the_quote_side() {
        let usdc = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
        let body = json!({"data": [pool("sol-usdc", crate::tx::WSOL, usdc, "500000")]});
        assert_eq!(rank_pools(&body, usdc)[0].side, "quote");
    }

    #[test]
    fn formats_times_like_pool_created_at() {
        assert_eq!(iso(1760094801), "2025-10-10T11:13:21Z"); // the 10 Oct 2025 swap
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert!(iso(1760094801).as_str() < "2026-05-01T00:00:06Z"); // predates today's SOL/USDC pool
    }

    #[test]
    fn sol_and_usdc_share_the_known_pool_from_opposite_sides() {
        let (sol, usdc) = (known_pool(crate::tx::WSOL).unwrap(), known_pool(ANCHORS[0]).unwrap());
        assert_eq!(sol.address, usdc.address);
        assert_eq!((sol.side, usdc.side), ("base", "quote"));
        assert!(known_pool("JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN").is_none());
    }

    #[test]
    fn stablecoins_count_as_one_dollar_unless_depegged() {
        let usdc = ANCHORS[0];
        let at = |close: f64| Reference {
            pool: known_pool(usdc).unwrap(), step: Step::Second, age: 0, band: 0.008,
            candle: candle(10, close - 0.004, close + 0.004, close), window: vec![candle(5, 0.99, 1.01, 1.0), candle(10, close, close, close)],
        };
        let r = peg(usdc, at(1.0034));
        assert_eq!((r.candle.close, r.band), (1.0, 0.0));
        assert!(r.window.iter().all(|c| c.close == 1.0));
        assert_eq!(peg(usdc, at(0.95)).candle.close, 0.95); // a real depeg stays visible
        assert_eq!(peg(crate::tx::WSOL, at(1.0034)).candle.close, 1.0034); // only stablecoins
    }

    fn candle(t: i64, low: f64, high: f64, close: f64) -> Candle {
        Candle { t, open: close, high, low, close, volume: 1.0 }
    }

    #[test]
    fn the_candle_holding_the_swap_never_counts() {
        // Swap at second 1000; the candle starting at 1000 may contain the swap itself.
        let c = [candle(1000, 90.0, 110.0, 105.0), candle(998, 99.9, 100.1, 100.0), candle(990, 99.0, 101.0, 100.5), candle(950, 50.0, 150.0, 100.0)];
        let (last, age, band, window) = reference(&c, Step::Second, 1000, 60).unwrap();
        assert_eq!((last.t, age), (998, 1));
        assert!((band - 0.02).abs() < 1e-9); // 101 - 99 over the last 15 s, on a close of 100
        assert_eq!(window.iter().map(|c| c.t).collect::<Vec<_>>(), [990, 998]); // 950 is too old
    }

    #[test]
    fn a_stale_candle_is_refused() {
        let c = [candle(900, 99.0, 101.0, 100.0)];
        assert!(reference(&c, Step::Second, 1000, 60).is_none()); // closed 99 s before the swap
        assert_eq!(reference(&c, Step::Minute, 1000, 900).map(|r| r.1), Some(40)); // as a minute candle: 40 s
    }

    #[test]
    fn reads_candles() {
        // Real SOL/USDC minute candles from the 2 Dec test.
        let body = json!({"data": {"attributes": {"ohlcv_list": [
            [1796195400, 72.31325229688345, 72.31532094551643, 72.31325229688345, 72.31532094551643, 3254.3854811825895],
            [1796195340, 72.31637484713333, 72.31637484713333, 72.31325229688345, 72.31325229688345, 66277.1865090045]
        ]}}});
        let c = parse_candles(&body).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[1].t, 1796195340);
        assert!((c[0].close - 72.3153).abs() < 1e-3);
    }
}
