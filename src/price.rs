//! Market prices from CoinGecko's on-chain data: pick a pool, read its candles.

use serde::Deserialize;
use serde_json::Value;

const BASE: &str = "https://pro-api.coingecko.com/api/v3/onchain/networks/solana";
/// Pools holding less than this are ignored: their "volume" is often wash trading.
const MIN_LIQUIDITY_USD: f64 = 10_000.0;
/// CoinGecko's Solana on-chain history starts here (1 May 2026): even pools from 2021
/// report this as `pool_created_at` and have no candles before it.
pub const HISTORY_START: i64 = 1_777_593_600;
/// A token is only priced from pools whose other side is one of these. A pool's USD
/// "liquidity" counts both sides, so a worthless token with a made-up price can make a
/// pool look like it holds billions (seen 3 Dec: "MONERO / SOL", $2.1B, created a day earlier).
const ANCHORS: [&str; 3] = [
    "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v", // USDC
    "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB", // USDT
    crate::tx::WSOL,
];

pub struct CoinGecko {
    http: reqwest::Client,
    key: String,
}

/// The pool a token is priced from, and which side of it the token is on.
#[derive(Debug, Clone)]
pub struct Pool {
    pub address: String,
    pub name: String,
    pub liquidity_usd: f64,
    pub side: &'static str, // "base" or "quote"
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
        Self { http, key }
    }

    async fn get(&self, url: &str) -> Result<Value, String> {
        let res = self.http.get(url).header("x-cg-pro-api-key", &self.key).send().await.map_err(|e| format!("CoinGecko unreachable: {e}"))?;
        let status = res.status();
        let body: Value = res.json().await.map_err(|e| format!("unreadable CoinGecko response: {e}"))?;
        if !status.is_success() {
            return Err(format!("CoinGecko {status}: {body}"));
        }
        Ok(body)
    }

    /// Pools with real liquidity that already existed at `ts`, best first (see `rank_pools`).
    /// Looks at up to 3 pages: older swaps may predate today's busiest pools.
    pub async fn pools(&self, mint: &str, ts: i64) -> Result<Vec<Pool>, String> {
        let before = iso(ts);
        for page in 1..=3 {
            let body = self.get(&format!("{BASE}/tokens/{mint}/pools?sort=h24_volume_usd_desc&page={page}")).await?;
            let pools: Vec<Pool> = rank_pools(&body, mint).into_iter().filter(|p| p.created_at.as_str() < before.as_str()).collect();
            if !pools.is_empty() {
                return Ok(pools);
            }
            if body["data"].as_array().map_or(true, |d| d.is_empty()) {
                break;
            }
        }
        Err(format!("no pool with at least ${MIN_LIQUIDITY_USD} liquidity existed for {mint} at {before}"))
    }

    /// Minute candles for `side` of `pool` up to `before` (unix seconds), newest first.
    pub async fn candles(&self, pool: &Pool, before: i64, limit: u32) -> Result<Vec<Candle>, String> {
        let url = format!(
            "{BASE}/pools/{}/ohlcv/minute?aggregate=1&before_timestamp={before}&limit={limit}&currency=usd&token={}",
            pool.address, pool.side
        );
        parse_candles(&self.get(&url).await?)
    }

    /// The last candle that fully closed before `ts`, from the best pool that has one.
    /// Tries the top 3 ranked pools: an older swap may predate today's best pool.
    pub async fn price_before(&self, mint: &str, ts: i64) -> Result<(Pool, Candle), String> {
        if ts < HISTORY_START {
            return Err(format!("CoinGecko's on-chain prices start on {}, and this swap is older", &iso(HISTORY_START)[..10]));
        }
        let mut tried = Vec::new();
        for pool in self.pools(mint, ts).await?.into_iter().take(3) {
            match self.candles(&pool, ts, 5).await {
                Ok(candles) => {
                    if let Some(c) = candles.into_iter().find(|c| c.t + 60 <= ts) {
                        return Ok((pool, c));
                    }
                    tried.push(format!("{}: no candle", pool.name));
                }
                Err(e) => tried.push(format!("{}: {e}", pool.name)),
            }
        }
        Err(format!("no price before the swap for {mint} ({})", tried.join("; ")))
    }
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
