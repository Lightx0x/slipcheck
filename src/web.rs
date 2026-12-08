//! The website: one page, server-rendered. Paste a signature, get a receipt.

use crate::check::{self, Card, Market, Outcome};
use crate::price::{self, CoinGecko};
use crate::receipt::Verdict;
use crate::tx::{self, Leg};
use axum::extract::{Query, State};
use axum::response::Html;
use axum::{routing::get, Router};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub struct App {
    pub http: reqwest::Client,
    pub cg: CoinGecko,
    pub rpc_url: String,
    /// Text that must never reach a page: the RPC URL and the API keys.
    pub secrets: Vec<String>,
    /// Finished pages by signature. A finalized transaction never changes, so a receipt
    /// (or a "not a swap") is final too; repeat checks are instant.
    pub done: Mutex<HashMap<String, Done>>,
}

#[derive(Clone)]
pub struct Done {
    /// Pill colour and label, without a time: a repeat shows its own time.
    colour: &'static str,
    label: &'static str,
    first_took: f64,
    receipt: String,
    explain: String,
}

/// Enough for a demo and a launch; the map is cleared when full (it refills with use).
const MAX_DONE: usize = 5_000;

#[derive(serde::Deserialize)]
pub struct Params {
    sig: Option<String>,
}

/// A real swap anyone can try with one click: the $2 SOL -> USDC Phantom swap behind the
/// demo story (0.86% measured vs Phantom's stated 0.85% fee).
const EXAMPLE_SIG: &str = "2vFnooFRaNm9bZa3iNuyuMcc7BNfXXMu752RiL2BwsYtEuPh7hvmJhf8i2c7YenTTtwQCgRLatcetk6PL8S1A6gr";

pub fn router(app: Arc<App>) -> Router {
    Router::new().route("/", get(home)).route("/og.png", get(og_image)).with_state(app)
}

/// The image link previews show (X, Discord, WhatsApp…): the example receipt, 1200×630.
async fn og_image() -> impl axum::response::IntoResponse {
    const OG_PNG: &[u8] = include_bytes!("../assets/og.png");
    ([("content-type", "image/png"), ("cache-control", "public, max-age=86400")], OG_PNG)
}

async fn home(State(app): State<Arc<App>>, Query(p): Query<Params>) -> Html<String> {
    page(&app, p.sig.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())).await
}

async fn page(app: &App, input: Option<String>) -> Html<String> {
    let (status, steps, receipt, explain) = match &input {
        None => (String::new(), String::new(), empty_receipt(), String::new()),
        Some(s) => match kind(s) {
            Kind::Signature => {
                let cached = app.done.lock().unwrap().get(s).cloned();
                match cached {
                    Some(d) => {
                        let text = format!("{} · 0.0s <span class=dim>(first check took {:.1}s)</span>", d.label, d.first_took);
                        (pill(d.colour, &text), steps_cached(), d.receipt, d.explain)
                    }
                    None => {
                        let started = std::time::Instant::now();
                        let outcome = scrub(check::check(&app.http, &app.cg, &app.rpc_url, s).await, &app.secrets);
                        let took = started.elapsed();
                        let (colour, label) = status(&outcome);
                        let d = Done { colour, label, first_took: took.as_secs_f64(), receipt: render(&outcome), explain: explain(&outcome) };
                        if is_final(&outcome) {
                            let mut done = app.done.lock().unwrap();
                            if done.len() >= MAX_DONE {
                                done.clear();
                            }
                            done.insert(s.clone(), d.clone());
                        }
                        let text = if colour == "red" { label.to_string() } else { format!("{label} · {:.1}s", took.as_secs_f64()) };
                        (pill(colour, &text), steps(&outcome, took), d.receipt, d.explain)
                    }
                }
            }
            Kind::Address => {
                let started = std::time::Instant::now();
                match check::wallet(&app.http, &app.cg, &app.rpc_url, s).await {
                    Err(e) => (pill("red", &esc(&clean(e, &app.secrets))), String::new(), empty_receipt(), String::new()),
                    Ok(w) => wallet_page(s, scrub_wallet(w, &app.secrets), started.elapsed()),
                }
            }
            Kind::Neither => (pill("red", "That isn't a Solana swap signature or wallet address"), String::new(), empty_receipt(), String::new()),
        },
    };
    Html(layout(input.as_deref().unwrap_or(""), &status, &steps, &receipt, &explain))
}

/// Safety net: errors shown to people never contain the RPC URL or a key, even if some
/// library puts them in its error text (the RPC URL carries the provider key; seen 5 Dec).
fn clean(mut s: String, secrets: &[String]) -> String {
    for secret in secrets.iter().filter(|x| x.len() >= 8) {
        s = s.replace(secret.as_str(), "[hidden]");
    }
    s
}

/// Each wallet receipt gets the same safety net as a single check.
fn scrub_wallet(mut w: check::Wallet, secrets: &[String]) -> check::Wallet {
    for c in &mut w.cards {
        if let Err(e) = &mut c.market {
            *e = clean(std::mem::take(e), secrets);
        }
    }
    w
}

fn scrub(o: Outcome, secrets: &[String]) -> Outcome {
    let clean = |s: String| clean(s, secrets);
    match o {
        Outcome::Error(e) => Outcome::Error(clean(e)),
        Outcome::NotSwap(e) => Outcome::NotSwap(clean(e)),
        other => other,
    }
}

/// Only results that can't change are kept: a priced receipt, or "not a swap". A missing
/// price may just be CoinGecko not having the last minutes yet, so it's checked again.
fn is_final(o: &Outcome) -> bool {
    matches!(o, Outcome::Swap(Card { market: Ok(_), .. }) | Outcome::NotSwap(_))
}

enum Kind {
    Signature,
    Address,
    Neither,
}

/// Signatures are exactly 64 bytes and addresses 32, written in base58.
fn kind(s: &str) -> Kind {
    match base58_len(s) {
        Some(64) => Kind::Signature,
        Some(32) => Kind::Address,
        _ => Kind::Neither,
    }
}

/// Decoded length of a base58 string, or None if it isn't base58. Each leading '1' is a
/// zero byte; the rest is one big number, rebuilt byte by byte.
fn base58_len(s: &str) -> Option<usize> {
    const ALPHABET: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    if s.is_empty() || s.len() > 100 {
        return None;
    }
    let mut bytes: Vec<u8> = Vec::new(); // little-endian
    for c in s.bytes() {
        let mut carry = ALPHABET.iter().position(|&a| a == c)? as u32;
        for b in bytes.iter_mut() {
            carry += *b as u32 * 58;
            *b = carry as u8;
            carry >>= 8;
        }
        while carry > 0 {
            bytes.push(carry as u8);
            carry >>= 8;
        }
    }
    Some(bytes.len() + s.bytes().take_while(|&c| c == b'1').count())
}

/// The status pill's colour and label for an outcome (the time is added by the caller).
fn status(outcome: &Outcome) -> (&'static str, &'static str) {
    match outcome {
        Outcome::Swap(Card { market: Ok(_), .. }) => ("green", "Receipt printed"),
        Outcome::Swap(Card { market: Err(e), .. }) if price_down(e) => ("amber", "Prices unavailable"),
        Outcome::Swap(Card { market: Err(e), .. }) if e.starts_with(check::TOO_SMALL) => ("amber", "Too small to check"),
        Outcome::Swap(Card { market: Err(e), .. }) if e.starts_with(check::NOT_ONE_SWAP) => ("amber", "Not checked"),
        Outcome::Swap(_) => ("amber", "No recent market price"),
        Outcome::NotSwap(_) => ("amber", "Not a swap"),
        Outcome::Error(_) => ("red", "Couldn't read that transaction"),
    }
}

/// The check, step by step, with how long each step took.
fn steps(outcome: &Outcome, took: std::time::Duration) -> String {
    let s = |d: std::time::Duration| format!("{:.1}s", d.as_secs_f64());
    let items: Vec<(bool, &str, String)> = match outcome {
        Outcome::Swap(c) => vec![
            (true, "Read the transaction from Solana", s(c.tx_time)),
            (c.market.is_ok(), "Found the market price just before it", s(c.price_time)),
            (c.market.is_ok(), "Worked out the cost", String::new()),
        ],
        Outcome::NotSwap(_) => vec![(true, "Read the transaction from Solana", s(took)), (false, "Not a simple swap, so nothing to price", String::new())],
        Outcome::Error(_) => vec![(false, "Couldn't read the transaction", s(took))],
    };
    let li: String = items
        .iter()
        .map(|(ok, text, time)| format!(r#"<li class="{}"><span>{text}</span><span class=dim>{time}</span></li>"#, if *ok { "ok" } else { "no" }))
        .collect();
    format!("<ol class=steps>{li}</ol>")
}

fn steps_cached() -> String {
    r#"<ol class=steps><li class=ok><span>Checked before, served instantly</span><span class=dim>0.0s</span></li></ol>"#.to_string()
}

/// The receipt's maths in plain words, with its own numbers.
fn explain(outcome: &Outcome) -> String {
    let Outcome::Swap(c) = outcome else { return String::new() };
    let Ok(m) = &c.market else { return String::new() };
    let r = &m.receipt;
    let (gave, got) = (format!("{} {}", amount(&c.swap.gave), esc(&c.gave_symbol)), format!("{} {}", amount(&c.swap.got), esc(&c.got_symbol)));
    let signed = pct(-r.cost_pct);
    let less_more = if r.cost_pct > 0.0 { "less" } else { "more" };
    let age = m.age.max(1);
    // 1: what was given, what it was worth, what came back.
    let first = if m.lines.len() == 1 {
        // One shared pool: explain in the tokens themselves.
        let market_got = c.swap.got.ui() * r.gave_usd / r.got_usd;
        let gap = market_got - c.swap.got.ui();
        format!(
            "You gave <b>{gave}</b>. At the market rate {age}s before your swap ({}), that was worth <b>{} {sym}</b>. You got <b>{got}</b> which is {} {sym} {less_more} than it was worth (<b>{signed}</b>).",
            esc(&m.lines[0]),
            check::sig(market_got),
            check::sig(gap.abs()),
            sym = esc(&c.got_symbol)
        )
    } else {
        format!(
            "You gave <b>{gave}</b>, worth <b>{}</b> at the market price {age}s before your swap. You got <b>{got}</b>, worth <b>{}</b>, which is {} {less_more} than what you gave was worth (<b>{signed}</b>).",
            usd(r.gave_usd),
            usd(r.got_usd),
            usd(r.cost_usd.abs())
        )
    };
    // 2: the range, how far off the "before" price could be from normal movement alone.
    let w = m.step.window();
    let window = if w >= 60 { format!("{} minutes", w / 60) } else { format!("{w} seconds") };
    let range = match &m.range {
        Some((base, low, high, quote)) => {
            // Say it in the direction where one token buys more than one of the other:
            // "1 SOL traded between 288.513 and 290.123 JUP", not "0.00344682 and 0.00346605 SOL".
            let (one, (low, high), other) = if *high < 1.0 { (quote, (1.0 / high, 1.0 / low), base) } else { (base, (*low, *high), quote) };
            let (lo, hi) = (check::sig(low), check::sig(high));
            // A quiet pool can show one price for the whole window: say it stayed, not "between X and X".
            if lo == hi {
                format!("In the {window} before your swap, the price didn't move, and 1 {} stayed at {lo} {} (<b>{:.2}%</b>).", esc(one), esc(other), r.band_pct)
            } else {
                format!("In the {window} before your swap, the price of 1 {} moved between {lo} and {hi} {} (<b>{:.2}%</b>).", esc(one), esc(other), r.band_pct)
            }
        }
        None => format!("In the {window} before your swap, the price moved by <b>{:.2}%</b>.", r.band_pct),
    };
    // Sizes only (both positive), so "more" and "less" read naturally; the words carry direction.
    let (off, moved) = (r.cost_pct.abs(), r.band_pct);
    let compare = format!("Your swap was {off:.2}% off the market price, {} than the {moved:.2}% the price moved", if r.verdict == Verdict::WithinNoise { "less" } else { "more" });
    let verdict = match r.verdict {
        Verdict::Cost => format!("{compare}, so you got a <b>worse price than the market</b>."),
        Verdict::Better => format!("{compare}, so you got a <b>better price than the market</b>."),
        Verdict::WithinNoise => format!("{compare}, so it counts as <b>a fair price</b>."),
    };
    // 3: the fees, apart from the swap: they pay for using Solana, not for the trade.
    let s = &c.swap;
    let fees = match (check::fee_usd(s.base_fee(), m.sol_usd), check::fee_usd(s.priority_fee(), m.sol_usd)) {
        // No combined figure: two rounded parts wouldn't always add up to a rounded sum.
        (Some(base), Some(prio)) if s.priority_fee() > 0 => format!(
            "</p><p>Separately, the network charged a {} base fee, fixed by Solana per signature, and a {} priority fee, usually set by your wallet or app to land the swap faster. Fees are shown on their own, not counted against the swap.",
            usd(base), usd(prio)
        ),
        (Some(base), _) => format!("</p><p>Separately, the network charged a {} base fee to process the transaction, fixed by Solana per signature. Fees are shown on their own, not counted against the swap.", usd(base)),
        _ => String::new(),
    };
    let p = format!("{first}</p><p>{range} {verdict}{fees}");
    format!("<details class=explain><summary>How this was worked out</summary><p>{p}</p></details>")
}


/// Wallet mode: a summary slip, then one receipt per swap, shown one at a time (‹ n / 20 ›).
/// The left column's explanation follows the slide on screen.
fn wallet_page(address: &str, w: check::Wallet, took: std::time::Duration) -> (String, String, String, String) {
    let secs = |d: std::time::Duration| format!("{:.1}s", d.as_secs_f64());
    let n = w.cards.len();
    let since = &price::iso(price::HISTORY_START)[..10];
    if n == 0 {
        let slip = paper(&format!(
            r#"<div class=row><span>WALLET {}</span></div><hr><div class=row><b>NO SWAPS FOUND</b></div><p class=note>None of the {} transactions this wallet made since {since} was a simple one-for-one swap it signed.</p><div class=stamp>NOTHING TO CHECK</div>"#,
            short(address),
            w.scanned
        ));
        let text = format!("No swaps since {since} · {}", secs(took));
        return (pill("amber", &text), String::new(), slip, String::new());
    }
    let sum = check::summary(&w.cards);
    let steps = format!(
        r#"<ol class=steps><li class=ok><span>Read {} transactions from Solana</span><span class=dim>{}</span></li><li class="{}"><span>Priced {} of {n} swaps</span><span class=dim>{}</span></li><li class=ok><span>Added up the totals</span><span class=dim></span></li></ol>"#,
        w.scanned,
        secs(w.fetch_time),
        if sum.priced > 0 { "ok" } else { "no" },
        sum.priced,
        secs(w.price_time)
    );
    let (mut slides, mut exps) = (String::new(), String::new());
    slides += &format!(r#"<div class="slide on" data-i=0>{}</div>"#, summary_slip(address, &w, &sum));
    exps += &format!(r#"<div class="exp on" data-i=0>{}</div>"#, summary_explain(&w, &sum));
    for (i, card) in w.cards.into_iter().enumerate() {
        let o = Outcome::Swap(card);
        slides += &format!(r#"<div class=slide data-i={}>{}</div>"#, i + 1, render(&o));
        exps += &format!(r#"<div class=exp data-i={}>{}</div>"#, i + 1, explain(&o));
    }
    let pager = format!(
        r#"<nav class=pager data-n={n}><button type=button onclick="go(-1,1)" aria-label="Previous">‹</button><span class=count onclick="edit()" title="Type a swap number">Summary</span><span class=jump hidden><input inputmode=numeric aria-label="Go to swap number" onkeydown="jump(event)" onblur="done()"> / {n}</span><button type=button onclick="go(1,1)" aria-label="Next">›</button></nav>"#
    );
    // Green only when every swap was priced; otherwise amber, saying how many were.
    let (colour, priced) = if sum.priced == n { ("green", String::new()) } else { ("amber", format!(" · {} priced", sum.priced)) };
    let text = format!("{n} swaps found in {} transactions{priced} · {}", w.scanned, secs(took));
    (pill(colour, &text), steps + &exps, slides + &pager, String::new())
}

fn summary_slip(address: &str, w: &check::Wallet, s: &check::Summary) -> String {
    let n = w.cards.len();
    let day = |t: i64| price::iso(t)[..10].to_string();
    let (newest, oldest) = (w.cards[0].swap.block_time, w.cards[n - 1].swap.block_time);
    let mut h = format!(
        r#"<div class=row><span>{} → {}</span></div><div class=row><span>WALLET {}</span><a href="https://solscan.io/account/{}" rel=noopener target=_blank>verify ↗</a></div><hr>"#,
        day(oldest),
        day(newest),
        short(address),
        esc(address)
    );
    h += &row("SWAPS CHECKED", &n.to_string(), "");
    h += &row("PRICED", &format!("{} of {n}", s.priced), "");
    h += &row("VERDICTS", &format!("{} worse · {} better · {} fair", s.worse, s.better, s.fair), "");
    // Only worse-than-market swaps can be the costliest; with none, the row is left out.
    if let Some((i, t, p)) = s.costliest {
        h += "<hr class=dash>";
        h += &format!(r##"<div class=row><span>COSTLIEST</span><span class=r>{} · {} <a href="#" onclick="return go({},0)">swap {} ›</a></span></div>"##, plus_usd(t), pct(p), i + 1, i + 1)
    }
    h += "<hr>";
    // Nothing priced means nothing to add up: a dash, not a confident $0.0000.
    let total = if s.priced == 0 { "—".to_string() } else { format!("{} · {}", plus_usd(s.total_usd), pct(s.total_pct)) };
    h += &format!(r#"<div class="row total"><b>TOTAL VS MARKET</b><b>{total}</b></div>"#);
    h += "<hr class=dash>";
    let fees = if w.cards.iter().any(|c| c.sol_usd.is_some()) { format!("−{}", usd(s.fees_usd)) } else { "—".to_string() };
    h += &row("NETWORK FEES", &fees, "");
    h += r#"<div class=stamp>WALLET SUMMARY</div><p class="note credit">Price data by <a href="https://www.coingecko.com" rel=noopener target=_blank>CoinGecko</a></p>"#;
    paper(&h)
}

fn summary_explain(w: &check::Wallet, s: &check::Summary) -> String {
    let n = w.cards.len();
    let since = &price::iso(price::HISTORY_START)[..10];
    let found = if n == check::WALLET_SWAPS { format!("the {n} most recent swaps") } else if n == 1 { "1 swap".to_string() } else { format!("{n} swaps") };
    let unpriced = n - s.priced;
    // Each reason once, in a fixed order.
    let reasons: Vec<&str> = w.cards.iter().filter_map(|c| c.market.as_ref().err().map(|e| unpriced_reason(e))).collect();
    let why = ["the price data couldn't be reached; try again in a moment", "no recent market price", "too small to check", "not one clear swap"]
        .into_iter()
        .filter(|r| reasons.contains(r))
        .collect::<Vec<_>>()
        .join("; ");
    let missing = match unpriced {
        0 => String::new(),
        1 => format!(" 1 couldn't be priced ({why}), so it's left out of the total."),
        k => format!(" {k} couldn't be priced ({why}), so they're left out of the total."),
    };
    format!(
        "<details class=explain><summary>How this was worked out</summary><p>Slipcheck found {found} made since {since}, reading {} transactions.{missing}</p><p>The total adds up what each swap got versus the market price the second before. Fair-price swaps count as zero.</p><p>The % is that total out of everything the wallet gave, so bigger swaps weigh more. Network fees (base and priority) are added up on their own, not counted against the swaps.</p><p>Use ‹ › under the receipt, or the arrow keys, to see each swap.</p></details>",
        w.scanned
    )
}

/// A failure on the price service's side (no connection, rate limit, server error), not a
/// missing price: worth trying again. Such results are never cached (see `is_final`).
fn price_down(e: &str) -> bool {
    ["CoinGecko unreachable", "unreadable CoinGecko", "CoinGecko 429", "CoinGecko 5"].iter().any(|p| e.contains(p))
}

/// The plain reason a swap has no verdict, for the wallet explanation.
fn unpriced_reason(e: &str) -> &'static str {
    if price_down(e) {
        "the price data couldn't be reached; try again in a moment"
    } else if e.starts_with(check::TOO_SMALL) {
        "too small to check"
    } else if e.starts_with(check::NOT_ONE_SWAP) {
        "not one clear swap"
    } else {
        "no recent market price"
    }
}

fn short(s: &str) -> String {
    if s.len() > 12 { format!("{}…{}", esc(&s[..5]), esc(&s[s.len() - 4..])) } else { esc(s) }
}

fn pill(colour: &str, text: &str) -> String {
    format!(r#"<p class="pill {colour}"><span class=dot></span>{text}</p>"#)
}

fn render(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Swap(card) => receipt(card),
        Outcome::NotSwap(reason) => paper(&format!(
            r#"<div class=row><b>NOT A SWAP</b></div><p class=note>{}</p><div class=stamp>NOTHING TO CHECK</div>"#,
            esc(&capital(reason))
        )),
        Outcome::Error(e) => paper(&format!(r#"<div class=row><b>COULDN'T READ IT</b></div><p class=note>{}</p>"#, esc(e))),
    }
}

fn receipt(c: &Card) -> String {
    let s = &c.swap;
    let when = price::iso(s.block_time).replace('T', " · ").replace('Z', " UTC");
    let sig_short = format!("{}…{}", &s.signature[..6], &s.signature[s.signature.len() - 4..]);
    let mut h = format!(
        r#"<div class=row><span>{when}</span></div>
<div class=row><span>SWAP {sig_short}</span><a href="https://solscan.io/tx/{sig}" rel=noopener target=_blank>verify ↗</a></div>
<hr>"#,
        sig = esc(&s.signature),
    );
    let (gave_usd, got_usd) = c.market.as_ref().map(|m| (usd(m.receipt.gave_usd), usd(m.receipt.got_usd))).unwrap_or_default();
    h += &row("YOU GAVE", &format!("{} {}", amount(&s.gave), esc(&c.gave_symbol)), &gave_usd);
    h += &row("YOU GOT", &format!("{} {}", amount(&s.got), esc(&c.got_symbol)), &got_usd);
    h += "<hr class=dash>";
    match &c.market {
        Ok(m) => h += &market(c, m),
        Err(e) => {
            // The detail (pools tried, API replies) is for the log, not for people.
            eprintln!("price: {e}");
            h += if price_down(e) {
                r#"<div class=row><b>PRICES UNAVAILABLE</b></div><p class=note>The price data couldn't be reached just now, so this swap can't be checked yet. Try again in a moment.</p>"#
            } else if e.starts_with(check::TOO_SMALL) {
                r#"<div class=row><b>TOO SMALL TO CHECK</b></div><p class=note>This swap was worth less than $0.01. At that size a tiny tip or one unit of rounding outweighs the swap itself, so no verdict is given.</p>"#
            } else if e.starts_with(check::NOT_ONE_SWAP) {
                r#"<div class=row><b>NOT ONE CLEAR SWAP</b></div><p class=note>The result is more than 50% away from the market price, which no real swap gets. Usually only part of the trade passed through this wallet (a bot's loop, or a tip read as the price), so no verdict is given.</p>"#
            } else {
                r#"<div class=row><b>NO RECENT MARKET PRICE</b></div><p class=note>None of these tokens' pools traded close enough to the swap to give a fair market price, so it can't be checked. If the swap is only minutes old, try again shortly.</p>"#
            };
            h += &fee_rows(s, c.sol_usd);
            h += r#"<div class=stamp>NOT CHECKED</div>"#;
        }
    }
    paper(&h)
}

fn market(c: &Card, m: &Market) -> String {
    let r = &m.receipt;
    let mut h = String::new();
    // "How this was worked out" says when: the second before the swap.
    for (i, line) in m.lines.iter().enumerate() {
        let label = if i == 0 { "MARKET PRICE".to_string() } else { String::new() };
        h += &format!(r#"<div class=row><span>{label}</span><span class=r>{}</span></div>"#, esc(line));
    }
    for (name, address) in &m.pools {
        h += &format!(
            r#"<div class=row><span class=dim>{} pool</span><a href="https://www.geckoterminal.com/solana/pools/{}" rel=noopener target=_blank>verify ↗</a></div>"#,
            esc(name),
            esc(address)
        );
    }
    // The bottom line is the trade alone. A difference inside the market's own movement isn't
    // counted as real, so it reads "at market". Fees follow, grouped, as information.
    h += "<hr>";
    let swap_value = if r.verdict == Verdict::WithinNoise { "at market".to_string() } else { format!("{} · {}", plus_usd(check::total_usd(m)), pct(-r.cost_pct)) };
    h += &format!(r#"<div class="row total"><b>SWAP VS MARKET</b><b>{swap_value}</b></div>"#);
    h += "<hr class=dash>";
    h += &fee_rows(&c.swap, m.sol_usd);
    let (class, stamp) = match r.verdict {
        Verdict::Cost => ("cost", "WORSE THAN MARKET"),
        Verdict::Better => ("better", "BETTER THAN MARKET"),
        Verdict::WithinNoise => ("noise", "FAIR PRICE"),
    };
    h + &format!(r#"<div class="stamp {class}">{stamp}</div><p class="note credit">Price data by <a href="https://www.coingecko.com" rel=noopener target=_blank>CoinGecko</a></p>"#)
}

fn lamports_sol(lamports: f64) -> String {
    format!("{} SOL", trim(&format!("{:.9}", lamports / 1e9)))
}

/// Fees and the deposit, grouped: in $ when SOL's price is known, else in SOL. Fees are signed
/// (they leave the wallet); the deposit isn't (it opened accounts, and a token account's comes
/// back when it's closed).
fn fee_rows(s: &tx::Swap, sol_usd: Option<f64>) -> String {
    let money = |lamports: u64| match check::fee_usd(lamports, sol_usd) {
        Some(x) => usd(x),
        None => lamports_sol(lamports as f64),
    };
    let mut h = row("NETWORK FEE", &format!("−{}", money(s.base_fee())), "");
    if s.priority_fee() > 0 {
        h += &row("PRIORITY FEE", &format!("−{}", money(s.priority_fee())), "");
    }
    // Only when the swap opened a token account.
    if s.rent_lamports > 0 {
        h += &row("ACCOUNT DEPOSIT", &money(s.rent_lamports as u64), "");
    }
    h
}

fn row(label: &str, value: &str, sub: &str) -> String {
    let sub = if sub.is_empty() { String::new() } else { format!(" <i>{sub}</i>") };
    format!(r#"<div class=row><span>{label}</span><span class=r>{value}{sub}</span></div>"#)
}

fn empty_receipt() -> String {
    paper(
        r#"<div class=row><span>SWAP</span><span>—</span></div><hr>
<div class=row><span>YOU GAVE</span><span>—</span></div><div class=row><span>YOU GOT</span><span>—</span></div><hr class=dash>
<div class=row><span>MARKET PRICE</span><span>—</span></div><hr>
<div class=row><b>SWAP VS MARKET</b><span>—</span></div><hr class=dash>
<div class=row><span>NETWORK FEE</span><span>—</span></div><div class=row><span>PRIORITY FEE</span><span>—</span></div><hr class=dash>
<p class=note>Paste a signature or a wallet address to print its receipt.</p>"#,
    )
}

fn paper(inner: &str) -> String {
    format!(r#"<section class=paper>{}<h2>S L I P C H E C K</h2>{inner}</section>"#, mark("paper-mark"))
}

/// The logo: a receipt printed in thermal-printer dots, with the tick left unprinted and a
/// torn bottom row (design C, chosen 5 Dec). Each `#` is one dot.
const PIXELS: [&str; 11] = ["#########", "#########", "#######..", "######..#", "#.###..##", "#..#..###", "##...####", "###.#####", "#########", "#########", "#.#.#.#.#"];

/// The dots as SVG squares in `fill` (a colour, or `currentColor` to follow the text).
fn dots(fill: &str) -> String {
    let mut out = String::new();
    for (y, row) in PIXELS.iter().enumerate() {
        for (x, c) in row.chars().enumerate() {
            if c == '#' {
                out += &format!("<rect x='{}' y='{}' width='4.2' height='4.2' fill='{fill}'/>", 10 + x * 5, 4 + y * 5);
            }
        }
    }
    out
}

fn mark(class: &str) -> String {
    format!(r#"<svg class={class} viewBox="0 0 64 64" shape-rendering=crispEdges aria-hidden=true>{}</svg>"#, dots("currentColor"))
}

/// The tab icon uses the small mark: the same grid filled solid on a 16-unit canvas, so each
/// cell lands on whole screen pixels and the tick stays readable at 16px.
fn favicon() -> String {
    let mut d = String::new();
    for (y, row) in PIXELS.iter().enumerate() {
        for (x, c) in row.chars().enumerate() {
            if c == '#' {
                d += &format!("M{} {}h1v1h-1z", 3 + x, 2 + y);
            }
        }
    }
    let svg = format!("<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16' shape-rendering='crispEdges'><path fill='#9945ff' d='{d}'/></svg>");
    format!("data:image/svg+xml,{}", svg.replace('#', "%23").replace('<', "%3C").replace('>', "%3E"))
}

/// Exact token amount from raw units: 2040210 with 6 decimals -> "2.04021".
fn amount(leg: &Leg) -> String {
    let d = leg.decimals as u32;
    let unit = 10u128.pow(d);
    let frac = format!("{:0width$}", leg.raw % unit, width = d as usize);
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() { (leg.raw / unit).to_string() } else { format!("{}.{frac}", leg.raw / unit) }
}

/// Cents for bigger amounts; four decimals under $10, where cents would hide the cost.
/// A signed amount: "+$0.0046" or "−$0.0172".
fn plus_usd(x: f64) -> String {
    if x > 0.0 { format!("+{}", usd(x)) } else { usd(x) }
}

/// A signed percentage: "+1.66%" or "−0.86%".
fn pct(x: f64) -> String {
    format!("{}{:.2}%", if x > 0.0 { "+" } else if x < 0.0 { "−" } else { "" }, x.abs())
}

fn usd(x: f64) -> String {
    let digits = if x.abs() >= 10.0 { 2 } else { 4 };
    let sign = if x < 0.0 { "−" } else { "" };
    format!("{sign}${:.digits$}", x.abs())
}

fn trim(s: &str) -> String {
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Escape text that came from outside (pool names, errors, the user's input).
fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// Two columns on wide screens (the check on the left, the receipt on the right); on a
/// phone it stacks: check, status, receipt, then the steps and the explanation.
fn layout(input: &str, status: &str, steps: &str, receipt: &str, explain: &str) -> String {
    format!(
        r#"<!doctype html><html lang=en><head><meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1">
<title>Slipcheck — what did that swap really cost you?</title>
<meta name=description content="Paste a Solana swap and get a receipt showing what you gave, what you got, and what it cost versus the market price just before it.">
<meta name=format-detection content="telephone=no">
<meta property="og:type" content="website">
<meta property="og:site_name" content="Slipcheck">
<meta property="og:url" content="https://slipcheck.fyi/">
<meta property="og:title" content="Slipcheck — what did that swap really cost you?">
<meta property="og:description" content="Paste a Solana swap and see whether you got a better, worse or fair price than the market just before it.">
<meta property="og:image" content="https://slipcheck.fyi/og.png">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta property="og:image:alt" content="A Slipcheck receipt for a $2 SOL to USDC swap in Phantom, 0.86% worse than the market">
<meta name="twitter:card" content="summary_large_image">
<link rel=preconnect href="https://fonts.googleapis.com"><link rel=preconnect href="https://fonts.gstatic.com" crossorigin>
<link href="https://fonts.googleapis.com/css2?family=Rethink+Sans:wght@400;500;700&family=IBM+Plex+Mono:wght@400;600&display=swap" rel=stylesheet>
<link rel=icon href="{icon}"><style>{CSS}</style><script>{THEME_JS}</script></head><body><main>
<div class=check>
<header><div class=top><h1><a class=home href="/">{logo}<span class=word>slipcheck<span class=cursor>_</span></span></a></h1><button class=theme type=button onclick="flipTheme()" aria-label="Switch between light and dark"><svg width=16 height=16 viewBox="0 0 16 16" aria-hidden=true><circle cx=8 cy=8 r=6.5 fill=none stroke=currentColor stroke-width=1.5 /><path d="M8 1.5a6.5 6.5 0 0 0 0 13z" fill=currentColor /></svg></button></div><p class=what>Checks if your swap got a better, worse or fair price than the market.</p></header>
<form method=get action="/" onsubmit="return busy(this.sig.value)"><input name=sig value="{value}" placeholder="Paste a signature or a wallet address" autocomplete=off spellcheck=false aria-label="Signature or wallet address"><button>Check</button></form>
<p class=try>No signature? <a href="/?sig={EXAMPLE_SIG}" onclick="busy(1)">Review a $2 SOL → USDC Phantom swap</a></p>
{status}
</div>
<div class=slip>{receipt}</div>
<div class=more>{steps}{explain}</div>
<footer>Amounts read from Solana · nothing to sign, read-only</footer>
</main></body></html>"#,
        value = esc(input),
        logo = mark("logo"),
        icon = favicon()
    )
}

/// Light or dark: follows the device until the toggle is used, then remembers the choice in
/// this browser. Runs before the page paints, so there's no flash of the wrong theme.
/// `busy` shows a running timer while the server works (cold checks can take seconds); the
/// receipt page then shows the real total.
/// coming back with the browser's Back button reloads, so the button is never left disabled.
const THEME_JS: &str = "try{var t=localStorage.getItem('theme');if(t)document.documentElement.dataset.theme=t}catch(e){}\
function flipTheme(){var d=document.documentElement,dark=d.dataset.theme?d.dataset.theme==='dark':matchMedia('(prefers-color-scheme: dark)').matches;\
d.dataset.theme=dark?'light':'dark';try{localStorage.setItem('theme',d.dataset.theme)}catch(e){}}\
function busy(v){if(!String(v).trim())return true;var c=document.querySelector('.check'),p=c.querySelector('.pill'),m=document.querySelector('.more');\
if(p)p.remove();if(m)m.style.display='none';document.querySelector('form button').disabled=true;\
var r=document.createElement('div');r.className='run';r.innerHTML='<span class=spin></span><span>Checking the '+(String(v).trim().length<60?'wallet':'swap')+'</span><span class=t>0.0s</span>';c.appendChild(r);\
var t0=Date.now();setInterval(function(){r.lastChild.textContent=((Date.now()-t0)/1000).toFixed(1)+'s'},100);return true}\
addEventListener('pageshow',function(e){if(e.persisted)location.reload()});\
document.documentElement.classList.add('js');var at=0;\
function go(d,rel){var p=document.querySelector('.pager');if(!p)return false;var n=+p.dataset.n;at=rel?(at+d+n+1)%(n+1):d;\
document.querySelectorAll('.slide,.exp').forEach(function(e){e.classList.toggle('on',+e.dataset.i===at)});\
p.querySelector('.count').textContent=at?at+' / '+n:'Summary';return false}\
function edit(){var j=document.querySelector('.jump'),i=j.firstChild;i.value=at||'';document.querySelector('.count').hidden=true;j.hidden=false;i.focus();i.select()}\
function done(){document.querySelector('.count').hidden=false;document.querySelector('.jump').hidden=true}\
function jump(e){var n=+document.querySelector('.pager').dataset.n,v=parseInt(e.target.value,10);if(e.key==='Enter'&&v>=0)go(Math.min(n,v),0);if(e.key==='Enter'||e.key==='Escape')e.target.blur()}\
addEventListener('keydown',function(e){if(e.target.tagName==='INPUT')return;if(e.key==='ArrowRight')go(1,1);if(e.key==='ArrowLeft')go(-1,1)});";

const CSS: &str = r#"
:root{--bg:#f4f2ec;--text:#6e695f;--strong:#0a0a0a;--line:#e3dfd5;--field:#fbfaf6;--btn-bg:#0a0a0a;--btn-fg:#f3efe7;--slip-shadow:drop-shadow(0 2px 6px rgba(0,0,0,.12));--paper:#fbf8f1;--ink:#2b2a27;--dim:#6e6a61;--cost:#b3261e;--better:#1f7a4d;--noise:#6b6b6b;--amber:#b7791f;--acc:#9945ff;--acc-text:#7c2fe0;--dots:rgba(0,0,0,.055)}
@media (prefers-color-scheme:dark){:root:not([data-theme=light]){--bg:#0a0a0a;--text:#a39e94;--strong:#f3efe7;--line:#262626;--field:#121212;--btn-bg:#f2f1e9;--btn-fg:#0a0a0a;--slip-shadow:drop-shadow(0 24px 40px rgba(0,0,0,.6));--acc-text:#a65cff;--dots:rgba(255,255,255,.045)}}
:root[data-theme=dark]{--bg:#0a0a0a;--text:#a39e94;--strong:#f3efe7;--line:#262626;--field:#121212;--btn-bg:#f2f1e9;--btn-fg:#0a0a0a;--slip-shadow:drop-shadow(0 24px 40px rgba(0,0,0,.6));--acc-text:#a65cff;--dots:rgba(255,255,255,.045)}
*{box-sizing:border-box}
body{margin:0;background:radial-gradient(var(--dots) 1px,transparent 1.5px) 0 0/22px 22px,var(--bg);color:var(--text);font:16px/1.5 "Rethink Sans",system-ui,sans-serif}
main{max-width:460px;margin:0 auto;padding:32px 16px 48px;display:grid;gap:0 48px;grid-template-areas:"check" "slip" "more" "foot"}
.check{grid-area:check}.slip{grid-area:slip}.more{grid-area:more}footer{grid-area:foot}
@media (min-width:900px){main{max-width:960px;padding-top:64px;grid-template-columns:1fr 440px;grid-template-rows:auto 1fr auto;grid-template-areas:"check slip" "more slip" "foot foot";align-items:start}.more>.steps:first-child{margin-top:0}}
.js .slide:not(.on),.js .exp:not(.on){display:none}
.pager{display:flex;justify-content:center;align-items:center;gap:16px;margin-top:14px;font-size:14px;color:var(--strong)}
.pager button{padding:6px 14px;border:1px solid var(--line);border-radius:6px;background:var(--field);color:var(--strong);font-size:16px;line-height:1}
.count,.jump{min-width:72px;text-align:center;font-variant-numeric:tabular-nums}.count{cursor:text}
.jump input{width:3.2em;padding:3px 4px;border:1px solid var(--acc);border-radius:6px;background:var(--field);color:var(--strong);font:inherit;text-align:center;outline:none}
.steps{list-style:none;margin:16px 0;padding:0;font-size:14px}
.steps li{display:flex;justify-content:space-between;gap:12px;padding:6px 0;border-bottom:1px solid var(--line)}
.steps li::before{content:"✓";color:#1f9d55;margin-right:8px}
.steps li.no::before{content:"–";color:var(--text)}
.steps li span:first-child{flex:1;color:var(--strong)}
.explain{margin:16px 0;font-size:14px}
.explain summary{cursor:pointer;color:var(--strong);font-weight:500;margin-bottom:8px}
.explain p{margin:0 0 10px}
.explain b{color:var(--strong);font-weight:500}
header h1{margin:0;color:var(--strong);font-size:32px;font-weight:700;display:flex;align-items:center;gap:10px}
.logo{width:34px;height:34px;color:var(--acc)}
.word{font-family:"IBM Plex Mono",ui-monospace,monospace;font-weight:600;font-size:30px;letter-spacing:-.01em}
.cursor{color:var(--acc)}
.home{display:flex;align-items:center;gap:10px;color:inherit;text-decoration:none}
.try{margin:-4px 0 16px;font-size:13px}
.try a{color:var(--acc-text)}
.top{display:flex;align-items:center;justify-content:space-between}
.theme{display:grid;place-items:center;width:34px;height:34px;padding:0;border:1px solid var(--line);border-radius:6px;background:var(--field);color:var(--strong)}
.paper-mark{display:block;width:22px;height:22px;margin:0 auto 6px}
header p{margin:4px 0 24px}
.what{max-width:460px}
form{display:flex;gap:8px;margin-bottom:16px}
input{flex:1;min-width:0;padding:11px 16px;border:1px solid var(--line);border-radius:6px;background:var(--field);color:var(--strong);font:inherit;font-size:14px}
button{padding:11px 20px;border:0;border-radius:6px;background:var(--btn-bg);color:var(--btn-fg);font:inherit;font-size:14px;font-weight:500;cursor:pointer}
input:focus{outline:2px solid var(--acc);outline-offset:1px}
@media(max-width:430px){input{padding:11px 12px}input::placeholder{font-size:13px}}
@media(max-width:380px){input::placeholder{font-size:12px}}
.pill{display:inline-flex;align-items:center;gap:8px;margin:0 0 16px;padding:6px 12px;border:1px solid var(--line);background:var(--field);border-radius:6px;font-size:14px;color:var(--strong)}
.pill .dim{color:var(--text)}
.dot{width:8px;height:8px;border-radius:50%;background:currentColor}
.run{display:flex;align-items:center;gap:10px;margin:0 0 16px;padding:8px 12px;border:1px solid var(--line);border-radius:6px;background:var(--field);font-size:14px;color:var(--strong)}
.run .t{margin-left:auto;font:12px "IBM Plex Mono",ui-monospace,monospace;color:var(--text);font-variant-numeric:tabular-nums}
.spin{width:12px;height:12px;border:1.5px solid var(--line);border-top-color:var(--acc);border-radius:50%;animation:spin .8s linear infinite}@keyframes spin{to{transform:rotate(1turn)}}
button:disabled{cursor:wait}
.green .dot{background:#1f9d55}.amber .dot{background:#d69e2e}.red .dot{background:#e53e3e}
/* Thermal-paper slip (design B, 5 Dec): faint grain, slight yellowing, rough torn bottom. */
.slip{filter:var(--slip-shadow)}
.paper{background:url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='160' height='160'%3E%3Cfilter id='n'%3E%3CfeTurbulence type='fractalNoise' baseFrequency='.9' numOctaves='2' stitchTiles='stitch'/%3E%3CfeColorMatrix values='0 0 0 0 .17 0 0 0 0 .16 0 0 0 0 .15 0 0 0 .09 0'/%3E%3C/filter%3E%3Crect width='100%25' height='100%25' filter='url(%23n)'/%3E%3C/svg%3E"),linear-gradient(var(--paper),#f4eee0);color:var(--ink);font:13px/1.55 "IBM Plex Mono",ui-monospace,monospace;padding:22px 22px 40px;clip-path:polygon(0 0,100% 0,100% calc(100% - 6px),99.6% calc(100% - 0.5px),97.9% calc(100% - 1.5px),95.5% calc(100% - 0.2px),92.6% calc(100% - 3.5px),90.6% calc(100% - 7.4px),87.1% calc(100% - 5.8px),84.2% calc(100% - 0.5px),81.3% calc(100% - 4.3px),78.0% calc(100% - 7.6px),75.5% calc(100% - 5.2px),72.9% calc(100% - 6.3px),70.7% calc(100% - 7.9px),68.1% calc(100% - 6.9px),65.2% calc(100% - 0.4px),62.8% calc(100% - 1.4px),59.8% calc(100% - 3.8px),58.0% calc(100% - 8.8px),55.9% calc(100% - 6.6px),52.7% calc(100% - 4.7px),50.0% calc(100% - 2.2px),47.1% calc(100% - 7.1px),45.0% calc(100% - 4.1px),42.4% calc(100% - 2.8px),40.0% calc(100% - 6.1px),38.1% calc(100% - 0.5px),36.5% calc(100% - 4.9px),34.2% calc(100% - 5.8px),31.6% calc(100% - 1.6px),28.4% calc(100% - 2.8px),26.7% calc(100% - 1.3px),24.6% calc(100% - 7.7px),23.0% calc(100% - 8.8px),20.7% calc(100% - 5.2px),17.3% calc(100% - 5.6px),15.4% calc(100% - 1.1px),12.2% calc(100% - 3.8px),10.6% calc(100% - 0.6px),8.2% calc(100% - 0.3px),5.7% calc(100% - 0.5px),3.4% calc(100% - 4.8px),1.8% calc(100% - 5.9px),0.0% calc(100% - 2.9px))}
.paper h2{margin:0 0 12px;text-align:center;font-size:14px;font-weight:600;letter-spacing:.12em}
.row{display:flex;justify-content:space-between;gap:12px}
.row .r{text-align:right}
.row i{font-style:normal;color:var(--dim);margin-left:6px}
.paper a{color:var(--ink)}
.dim,.note{color:var(--dim)}
.note{margin:4px 0;font-size:12px}
.credit{margin-top:20px;text-align:center}
@media (max-width:480px){.paper{font-size:12px;padding:18px 14px 36px}}
hr{border:0;border-top:1px solid var(--ink);margin:9px 0}
hr.dash{border-top:1px dashed var(--dim)}
.big{font-size:20px;font-weight:600;margin:2px 0 4px}
.total{align-items:baseline;margin:2px 0 4px}.total b:last-child{font-size:20px}
.stamp{margin:26px auto 0;width:max-content;padding:6px 14px;border:2px solid var(--noise);color:var(--noise);font-weight:600;letter-spacing:.05em;transform:rotate(-3deg)}
.stamp.cost{border-color:var(--cost);color:var(--cost)}
.stamp.better{border-color:var(--better);color:var(--better)}
footer{margin-top:24px;font-size:12px;text-align:center}
footer a{color:inherit}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_service_failures_ask_to_try_again() {
        assert!(price_down("no recent price before the swap for X (CoinGecko unreachable: error sending request)"));
        assert!(price_down("CoinGecko 429 Too Many Requests: {}"));
        assert!(price_down("CoinGecko 503 Service Unavailable: {}"));
        assert!(!price_down("no recent price before the swap for X (Warren / SOL second: no candle)"));
        assert!(!price_down("CoinGecko 404 Not Found: {}"));
    }

    #[test]
    fn amounts_are_exact() {
        let leg = |raw, decimals| Leg { mint: String::new(), raw, decimals };
        assert_eq!(amount(&leg(2_040_210, 6)), "2.04021");
        assert_eq!(amount(&leg(29_904_258, 9)), "0.029904258");
        assert_eq!(amount(&leg(5_000_000, 6)), "5");
    }

    #[test]
    fn tells_signatures_from_addresses() {
        assert!(matches!(kind("4coMqRdeNsj3VcUnSrVGS925MWRY1N756c1MLQ7j2ptuFWXGPUCysBeyyxgBZmu92QikprCDjkaEeg6gHEBnnWGo"), Kind::Signature));
        assert!(matches!(kind("3bR2tK5YcWcEMLDQqTVwiVQVPvKvMCGjMuRdje22MT1X"), Kind::Address));
        assert!(matches!(kind("<script>"), Kind::Neither));
        // Right characters, wrong length: eight characters short of a real signature. (One
        // character short can still decode to 64 bytes; the RPC then reports "not found".)
        assert!(matches!(kind("4coMqRdeNsj3VcUnSrVGS925MWRY1N756c1MLQ7j2ptuFWXGPUCysBeyyxgBZmu92QikprCDjkaE"), Kind::Neither));
        assert!(matches!(kind("4coMqRdeNsj3VcUnSrVGS925MWRY1N756c1MLQ7j2ptuFWXGPUCysBeyyxgBZmu92QikprCDjkaEeg6gHEBnnWG"), Kind::Signature));
    }

    #[test]
    fn secrets_never_reach_the_page() {
        let url = "https://mainnet.helius-rpc.com/?api-key=00000000-1111-2222-3333-444444444444".to_string();
        let key = "00000000-1111-2222-3333-444444444444".to_string();
        let Outcome::Error(e) = scrub(Outcome::Error(format!("error sending request for url ({url})")), &[url, key]) else { panic!() };
        assert!(!e.contains("api-key") && !e.contains("4444"), "{e}");
    }

    #[test]
    fn money_reads_naturally() {
        assert_eq!(usd(-0.0038), "−$0.0038");
        assert_eq!(usd(87.9044), "$87.90");
    }

    #[test]
    fn outside_text_is_escaped() {
        assert_eq!(esc(r#"<b>"x"&'"#), "&lt;b&gt;&quot;x&quot;&amp;&#39;");
    }
}


