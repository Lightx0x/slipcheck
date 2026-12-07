//! Read a transaction and work out what its signer gave and got.

use serde::Deserialize;
use std::collections::BTreeMap;

pub const WSOL: &str = "So11111111111111111111111111111111111111112";

#[derive(Deserialize)]
pub struct Tx {
    pub slot: u64,
    #[serde(rename = "blockTime")]
    pub block_time: i64,
    transaction: Inner,
    meta: Meta,
}

#[derive(Deserialize)]
struct Inner {
    signatures: Vec<String>,
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    #[serde(rename = "accountKeys")]
    account_keys: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    err: Option<serde_json::Value>,
    fee: u64,
    pre_balances: Vec<u64>,
    post_balances: Vec<u64>,
    pre_token_balances: Vec<TokenBalance>,
    post_token_balances: Vec<TokenBalance>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenBalance {
    account_index: usize,
    mint: String,
    owner: Option<String>,
    ui_token_amount: Amount,
}

#[derive(Deserialize)]
struct Amount {
    amount: String,
    decimals: u8,
}

/// One asset leg: a raw amount in base units, plus its decimals.
#[derive(Debug, Clone, PartialEq)]
pub struct Leg {
    pub mint: String,
    pub raw: u128,
    pub decimals: u8,
}

impl Leg {
    pub fn ui(&self) -> f64 {
        self.raw as f64 / 10f64.powi(self.decimals as i32)
    }
}

#[derive(Debug)]
pub struct Swap {
    pub signature: String,
    pub signer: String,
    pub slot: u64,
    pub block_time: i64,
    pub gave: Leg,
    pub got: Leg,
    pub fee_lamports: u64,
    /// Signatures on the transaction: each costs the fixed base fee.
    pub signatures: u64,
    /// Deposit for accounts this transaction opened (+), or refunded for the wallet's token
    /// accounts it closed (-). Some deposits come back (a token account can be closed), some
    /// may not (an account a program opened for the wallet); none is part of the swap.
    pub rent_lamports: i128,
}

/// Solana's base fee: a fixed 5,000 lamports per signature. The rest of the fee is the priority fee.
pub const BASE_FEE_PER_SIGNATURE: u64 = 5_000;

impl Swap {
    pub fn base_fee(&self) -> u64 {
        (self.signatures * BASE_FEE_PER_SIGNATURE).min(self.fee_lamports)
    }

    pub fn priority_fee(&self) -> u64 {
        self.fee_lamports - self.base_fee()
    }
}

#[derive(Debug, PartialEq)]
pub enum NotSwap {
    Failed,
    NothingMoved,
    /// Assets only left the wallet (a transfer or payment), never arrived.
    OnlyOut(usize),
    /// Assets only arrived (a transfer, claim or airdrop), never left.
    OnlyIn(usize),
    Complex(usize),
}

impl std::fmt::Display for NotSwap {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            NotSwap::Failed => write!(f, "the transaction failed, so nothing was swapped"),
            NotSwap::NothingMoved => write!(f, "no tokens changed hands in this transaction"),
            NotSwap::OnlyOut(_) => write!(f, "assets only left this wallet (a transfer or payment), so this isn't a swap"),
            NotSwap::OnlyIn(_) => write!(f, "assets only arrived in this wallet (a transfer, a claim, an airdrop, or an arbitrage loop that ended where it started), so this isn't a swap"),
            NotSwap::Complex(n) => write!(f, "{n} assets changed; only simple one-for-one swaps are checked"),
        }
    }
}

impl Tx {
    /// What the signer gave and got. SOL and wrapped SOL count as one asset;
    /// the fee and refundable account rent are kept out of the swap.
    pub fn swap(&self) -> Result<Swap, NotSwap> {
        let m = &self.meta;
        if m.err.is_some() {
            return Err(NotSwap::Failed);
        }
        let signer = &self.transaction.message.account_keys[0];

        // Token balances owned by the signer, keyed by account index.
        let owned = |list: &[TokenBalance]| -> BTreeMap<usize, (String, u128, u8)> {
            list.iter()
                .filter(|b| b.owner.as_deref() == Some(signer.as_str()))
                .map(|b| {
                    let raw = b.ui_token_amount.amount.parse().unwrap_or(0);
                    (b.account_index, (b.mint.clone(), raw, b.ui_token_amount.decimals))
                })
                .collect()
        };
        let (pre, post) = (owned(&m.pre_token_balances), owned(&m.post_token_balances));

        // Net change per mint, plus the refund for the wallet's token accounts closed here.
        let mut delta: BTreeMap<String, (i128, u8)> = BTreeMap::new();
        let mut rent: i128 = 0;
        for i in pre.keys().chain(post.keys()).collect::<std::collections::BTreeSet<_>>() {
            let (mint, dec) = pre.get(i).or(post.get(i)).map(|(m, _, d)| (m.clone(), *d)).unwrap();
            let before = pre.get(i).map_or(0, |b| b.1) as i128;
            let after = post.get(i).map_or(0, |b| b.1) as i128;
            delta.entry(mint.clone()).or_insert((0, dec)).0 += after - before;
            if pre.contains_key(i) && !post.contains_key(i) {
                rent -= m.pre_balances[*i] as i128 - if mint == WSOL { before } else { 0 };
            }
        }
        // SOL that opened a new account (empty before, funded after) is a deposit, not part of
        // the swap: the wallet's own token accounts, a recipient's account, or an account a
        // program opens for the wallet. Wrapped SOL held in a new account is trade, not deposit.
        let wrapped_after = |i: usize| -> i128 {
            m.post_token_balances.iter().find(|b| b.account_index == i && b.mint == WSOL).map_or(0, |b| b.ui_token_amount.amount.parse().unwrap_or(0))
        };
        let opened: i128 = (1..m.pre_balances.len().min(m.post_balances.len()))
            .filter(|&i| m.pre_balances[i] == 0 && m.post_balances[i] > 0)
            .map(|i| m.post_balances[i] as i128 - wrapped_after(i))
            .sum();
        // Only what the wallet itself paid: a new account funded from elsewhere (a swap's
        // output sent to a fresh address) is no deposit of this wallet's.
        let paid = (m.pre_balances[0] as i128 - m.post_balances[0] as i128 - m.fee as i128).max(0);
        rent += opened.min(paid);

        // Native SOL: add back the fee and the rent, then merge into wrapped SOL.
        let native = m.post_balances[0] as i128 - m.pre_balances[0] as i128 + m.fee as i128 + rent;
        delta.entry(WSOL.to_string()).or_insert((0, 9)).0 += native;
        delta.retain(|_, (d, _)| *d != 0);

        let leg = |(mint, (d, dec)): (&String, &(i128, u8))| Leg { mint: mint.clone(), raw: d.unsigned_abs(), decimals: *dec };
        let out: Vec<Leg> = delta.iter().filter(|(_, (d, _))| *d < 0).map(leg).collect();
        let inc: Vec<Leg> = delta.iter().filter(|(_, (d, _))| *d > 0).map(leg).collect();
        match (out.len(), inc.len()) {
            (0, 0) => Err(NotSwap::NothingMoved),
            (1, 1) => Ok(Swap {
                signature: self.transaction.signatures[0].clone(),
                signer: signer.clone(),
                slot: self.slot,
                block_time: self.block_time,
                gave: out[0].clone(),
                got: inc[0].clone(),
                fee_lamports: m.fee,
                signatures: self.transaction.signatures.len() as u64,
                rent_lamports: rent,
            }),
            (o, 0) => Err(NotSwap::OnlyOut(o)),
            (0, i) => Err(NotSwap::OnlyIn(i)),
            (o, i) => Err(NotSwap::Complex(o + i)),
        }
    }
}

/// Parse a getTransaction JSON-RPC response. Errors are plain words for people.
pub fn parse(body: &str) -> Result<Tx, String> {
    #[derive(Deserialize)]
    struct Resp {
        result: Option<Tx>,
        error: Option<serde_json::Value>,
    }
    let r: Resp = serde_json::from_str(body).map_err(|e| {
        eprintln!("rpc: unreadable response: {e}");
        "Got an unexpected answer from Solana. Try again in a moment.".to_string()
    })?;
    if let Some(e) = r.error {
        eprintln!("rpc: error {e}");
        return Err(rpc_error(e["code"].as_i64().unwrap_or(0)));
    }
    r.result.ok_or_else(|| {
        "Transaction not found. If you just made it, wait about 15 seconds for it to be finalized; otherwise check the signature for a typo.".into()
    })
}

/// Parse one `getTransactionsForAddress` page: the transactions and the token for the next
/// page (None when there are no more).
pub fn parse_page(body: &str) -> Result<(Vec<Tx>, Option<String>), String> {
    #[derive(Deserialize)]
    struct Page {
        data: Vec<Tx>,
        #[serde(rename = "paginationToken")]
        pagination_token: Option<String>,
    }
    #[derive(Deserialize)]
    struct Resp {
        result: Option<Page>,
        error: Option<serde_json::Value>,
    }
    let r: Resp = serde_json::from_str(body).map_err(|e| {
        eprintln!("rpc: unreadable wallet page: {e}");
        "Got an unexpected answer from Solana. Try again in a moment.".to_string()
    })?;
    if let Some(e) = r.error {
        eprintln!("rpc: wallet error {e}");
        // -32601: method not found, i.e. the provider isn't Helius.
        return Err(if e["code"].as_i64() == Some(-32601) {
            "Wallet checks need a Helius connection, which isn't set up here. Single swaps still work.".into()
        } else {
            rpc_error(e["code"].as_i64().unwrap_or(0))
        });
    }
    let page = r.result.ok_or("Got an unexpected answer from Solana. Try again in a moment.")?;
    Ok((page.data, page.pagination_token))
}

impl Tx {
    /// The transaction's fee payer and first signer: a wallet's own swaps are the ones it signed.
    pub fn signer(&self) -> &str {
        &self.transaction.message.account_keys[0]
    }
}

/// Standard Solana RPC error codes, in plain words.
fn rpc_error(code: i64) -> String {
    match code {
        -32602 => "That isn't a valid transaction signature.".into(),
        -32015 => "This transaction uses a format Slipcheck can't read yet.".into(),
        -32004 | -32007 | -32009 | -32011 => "Solana's data provider no longer has this transaction's details (it may be very old).".into(),
        -32005 | -32016 => "Solana's data provider is catching up. Try again in a few seconds.".into(),
        _ => format!("Solana returned an error for this transaction (code {code})."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Tx {
        parse(&std::fs::read_to_string(format!("tests/fixtures/{name}.json")).unwrap()).unwrap()
    }

    #[test]
    fn noop_bot_is_not_a_swap() {
        assert_eq!(fixture("noop_v1").swap().unwrap_err(), NotSwap::NothingMoved);
    }

    #[test]
    fn arbitrage_loop_only_brings_sol_in() {
        assert_eq!(fixture("swap2").swap().unwrap_err(), NotSwap::OnlyIn(1));
    }

    #[test]
    fn usdc_sent_out_with_recipient_account_rent_is_not_a_swap() {
        // Legacy tx: all USDC sent out, plus SOL paid to open the recipient's token account,
        // which is a deposit, not a trade: only the USDC leaves.
        assert_eq!(fixture("twoout").swap().unwrap_err(), NotSwap::OnlyOut(1));
    }

    #[test]
    fn sol_to_usdc() {
        let s = fixture("swap1").swap().unwrap();
        assert_eq!(s.gave.mint, WSOL);
        assert_eq!(s.got.mint, "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v");
        assert_eq!(s.got.raw, 110_721);
    }

    #[test]
    fn real_phantom_swap() {
        let s = fixture("own1").swap().unwrap();
        assert_eq!((s.gave.mint.as_str(), s.gave.raw), (WSOL, 29_904_258));
        assert_eq!(s.got.raw, 1_983_228);
        assert_eq!((s.fee_lamports, s.rent_lamports), (46_162, 0));
        // Two signatures (the wallet and a co-signer): 10,000 base, the rest priority.
        assert_eq!((s.base_fee(), s.priority_fee()), (10_000, 36_162));
    }

    #[test]
    fn token_to_sol() {
        let s = fixture("swap3").swap().unwrap();
        assert_eq!(s.gave.mint, "F48FcVZSX7yj17mN8ig4GQKY6gM4QK3gzRgxTrTegam4");
        assert_eq!(s.gave.raw, 129_572_983);
        assert_eq!(s.got.mint, WSOL);
    }

    #[test]
    fn rpc_errors_read_as_plain_words() {
        let err = |code: i64| parse(&format!(r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":{code},"message":"x"}}}}"#)).err().unwrap();
        assert_eq!(err(-32602), "That isn't a valid transaction signature.");
        assert!(err(-32015).contains("can't read yet"));
        assert!(parse(r#"{"jsonrpc":"2.0","id":1,"result":null}"#).err().unwrap().starts_with("Transaction not found"));
        assert!(!parse("<html>").err().unwrap().contains("html"));
    }

    #[test]
    fn wallet_page_reads_transactions_and_the_next_page() {
        let item = |n: &str| {
            let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(format!("tests/fixtures/{n}.json")).unwrap()).unwrap();
            v["result"].clone()
        };
        let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"data": [item("own1"), item("twoout")], "paginationToken": "400:7"}});
        let (txs, next) = parse_page(&body.to_string()).unwrap();
        assert_eq!((txs.len(), next.as_deref()), (2, Some("400:7")));
        assert_eq!(txs[0].signer(), "J34btC5QhyEaqQ2UCK9VHQuXGapuvscjtXpLfbwibQRZ");
        assert!(txs[0].swap().is_ok() && txs[1].swap().is_err());
        let not_helius = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"Method not found"}}"#;
        assert!(parse_page(not_helius).err().unwrap().contains("Helius"));
    }

    // From the 4 Dec test set; amounts checked against Solscan.
    #[test]
    fn usdc_to_jup_on_jupiter_opening_a_token_account() {
        let s = fixture("own2_usdc_jup").swap().unwrap();
        assert_eq!((s.gave.mint.as_str(), s.gave.raw), ("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v", 2_040_210));
        assert_eq!((s.got.mint.as_str(), s.got.raw), ("JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN", 9_341_731));
        assert_eq!((s.fee_lamports, s.rent_lamports), (64_941, 1_488_440));
    }

    #[test]
    fn jup_to_sol_through_dflow() {
        let s = fixture("own3_jup_sol").swap().unwrap();
        assert_eq!((s.gave.raw, s.got.mint.as_str(), s.got.raw), (9_341_731, WSOL, 32_143_135));
        assert_eq!((s.fee_lamports, s.rent_lamports), (12_247, 0));
    }

    #[test]
    fn sol_to_zec_on_orca() {
        let s = fixture("sol_zec_orca").swap().unwrap();
        assert_eq!((s.gave.mint.as_str(), s.gave.raw), (WSOL, 9_712_069_040));
        assert_eq!((s.got.mint.as_str(), s.got.raw), ("A7bdiYdS5GjqGFtxf17ppRHtDKPkkRqbKtR27dxvQXaS", 68_353_326));
    }

    #[test]
    fn three_pool_loop_back_to_sol_is_not_a_swap() {
        // SOL -> CAR (Meteora) -> USDC (Raydium) -> SOL (Meteora): only a little SOL comes back.
        assert_eq!(fixture("loop_meteora").swap().unwrap_err(), NotSwap::OnlyIn(1));
    }
}
