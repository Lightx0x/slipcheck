//! Standard Solana JSON-RPC calls (works with any provider).

use serde_json::json;

/// Raw `getTransaction` response for one signature; `tx::parse` reads it. Errors are plain
/// words for people. The RPC URL carries the provider key, so it never appears in an error:
/// details go to the server log with the URL stripped.
pub async fn get_transaction(http: &reqwest::Client, url: &str, signature: &str) -> Result<String, String> {
    let body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "getTransaction",
        "params": [signature, {"encoding": "json", "maxSupportedTransactionVersion": 1, "commitment": "finalized"}]
    });
    let res = http.post(url).json(&body).send().await.map_err(|e| {
        eprintln!("rpc: {}", e.without_url());
        "Couldn't reach Solana right now. Try again in a moment.".to_string()
    })?;
    match res.status().as_u16() {
        200 => {}
        429 => return Err("Solana's data provider is busy right now. Try again in a few seconds.".into()),
        401 | 403 => {
            eprintln!("rpc: HTTP {} — the RPC_URL key was rejected (rotated or wrong?)", res.status().as_u16());
            return Err("Slipcheck can't reach Solana right now (a setup problem on our side). Please try again later.".into());
        }
        s => {
            eprintln!("rpc: HTTP {s}");
            return Err(format!("Solana's data provider returned an error (HTTP {s}). Try again in a moment."));
        }
    }
    res.text().await.map_err(|e| {
        eprintln!("rpc: {}", e.without_url());
        "Lost the connection to Solana while reading. Try again.".to_string()
    })
}
