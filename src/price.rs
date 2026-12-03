//! Market prices from CoinGecko's on-chain data: pick a pool, read its candles.

use serde::Deserialize;
use serde_json::Value;

const BASE: &str = "https://pro-api.coingecko.com/api/v3/onchain/networks/solana";
/// Pools holding less than this are ignored: their "volume" is often wash trading.
const MIN_LIQUIDITY_USD: f64 = 10_000.0;
/// Pairs priced against these convert cleanly to dollars, so they win ties.
const PREFERRED_QUOTES: [&str; 3] = [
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

    /// The busiest pool with real liquidity for this token.
    pub async fn pool(&self, mint: &str) -> Result<Pool, String> {
        let body = self.get(&format!("{BASE}/tokens/{mint}/pools?sort=h24_volume_usd_desc")).await?;
        pick_pool(&body, mint).ok_or_else(|| format!("no pool with at least ${MIN_LIQUIDITY_USD} liquidity for {mint}"))
    }

    /// Minute candles for `side` of `pool` up to `before` (unix seconds), newest first.
    pub async fn candles(&self, pool: &Pool, before: i64, limit: u32) -> Result<Vec<Candle>, String> {
        let url = format!(
            "{BASE}/pools/{}/ohlcv/minute?aggregate=1&before_timestamp={before}&limit={limit}&currency=usd&token={}",
            pool.address, pool.side
        );
        Ok(parse_candles(&self.get(&url).await?))
    }
}

/// Highest-volume pool above the liquidity floor, preferring stablecoin/SOL pairs.
/// The API already sorts by 24h volume, so the first match in each pass is the busiest.
pub fn pick_pool(body: &Value, mint: &str) -> Option<Pool> {
    let id = format!("solana_{mint}");
    let candidates: Vec<(Pool, bool)> = body["data"].as_array()?.iter().filter_map(|p| {
        let a = &p["attributes"];
        let liquidity_usd: f64 = a["reserve_in_usd"].as_str()?.parse().ok()?;
        if liquidity_usd < MIN_LIQUIDITY_USD {
            return None;
        }
        let rel = &p["relationships"];
        let (side, other) = if rel["base_token"]["data"]["id"] == id.as_str() { ("base", "quote_token") } else { ("quote", "base_token") };
        let other_mint = rel[other]["data"]["id"].as_str()?.trim_start_matches("solana_");
        let pool = Pool {
            address: a["address"].as_str()?.to_string(),
            name: a["name"].as_str().unwrap_or("").to_string(),
            liquidity_usd,
            side,
        };
        Some((pool, PREFERRED_QUOTES.contains(&other_mint)))
    }).collect();
    let preferred = candidates.iter().find(|(_, pref)| *pref);
    preferred.or(candidates.first()).map(|(pool, _)| pool.clone())
}

pub fn parse_candles(body: &Value) -> Vec<Candle> {
    #[derive(Deserialize)]
    struct Row(i64, f64, f64, f64, f64, f64);
    let rows: Vec<Row> = serde_json::from_value(body["data"]["attributes"]["ohlcv_list"].clone()).unwrap_or_default();
    rows.into_iter().map(|Row(t, open, high, low, close, volume)| Candle { t, open, high, low, close, volume }).collect()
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
    fn skips_wash_pools_and_prefers_stable_pairs() {
        // Sorted by volume, like the API. Shapes from the 2 Dec test: wash pools with near-zero liquidity.
        let body = json!({"data": [
            pool("wash", "AGORA", crate::tx::WSOL, "0.001472061439"),
            pool("other", crate::tx::WSOL, "XTEN", "209547.0006"),
            pool("sol-usdc", crate::tx::WSOL, "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v", "19113990.6524"),
        ]});
        let p = pick_pool(&body, crate::tx::WSOL).unwrap();
        assert_eq!((p.address.as_str(), p.side), ("sol-usdc", "base"));
    }

    #[test]
    fn knows_when_the_token_is_the_quote_side() {
        let body = json!({"data": [pool("bonk-sol", "BONK", crate::tx::WSOL, "500000")]});
        assert_eq!(pick_pool(&body, crate::tx::WSOL).unwrap().side, "quote");
    }

    #[test]
    fn reads_candles() {
        // Real SOL/USDC minute candles from the 2 Dec test.
        let body = json!({"data": {"attributes": {"ohlcv_list": [
            [1796195400, 72.31325229688345, 72.31532094551643, 72.31325229688345, 72.31532094551643, 3254.3854811825895],
            [1796195340, 72.31637484713333, 72.31637484713333, 72.31325229688345, 72.31325229688345, 66277.1865090045]
        ]}}});
        let c = parse_candles(&body);
        assert_eq!(c.len(), 2);
        assert_eq!(c[1].t, 1796195340);
        assert!((c[0].close - 72.3153).abs() < 1e-3);
    }
}
