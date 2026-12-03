//! Standard Solana JSON-RPC calls (works with any provider).

use serde_json::json;

/// Raw `getTransaction` response for one signature; `tx::parse` reads it.
pub async fn get_transaction(http: &reqwest::Client, url: &str, signature: &str) -> Result<String, String> {
    let body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "getTransaction",
        "params": [signature, {"encoding": "json", "maxSupportedTransactionVersion": 1, "commitment": "finalized"}]
    });
    let res = http.post(url).json(&body).send().await.map_err(|e| format!("RPC unreachable: {e}"))?;
    res.text().await.map_err(|e| format!("unreadable RPC response: {e}"))
}
