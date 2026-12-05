//! The website: one page, server-rendered. Paste a signature, get a receipt.

use crate::check::{self, Card, Market, Outcome};
use crate::price::{self, CoinGecko, Step};
use crate::receipt::Verdict;
use crate::tx::{self, Leg};
use axum::extract::{Query, State};
use axum::response::Html;
use axum::{routing::get, Router};
use std::sync::Arc;

pub struct App {
    pub http: reqwest::Client,
    pub cg: CoinGecko,
    pub rpc_url: String,
}

#[derive(serde::Deserialize)]
pub struct Params {
    sig: Option<String>,
}

pub fn router(app: Arc<App>) -> Router {
    Router::new().route("/", get(page)).with_state(app)
}

async fn page(State(app): State<Arc<App>>, Query(p): Query<Params>) -> Html<String> {
    let input = p.sig.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let (status, body) = match &input {
        None => (String::new(), empty_receipt()),
        Some(s) => match kind(s) {
            Kind::Signature => {
                let started = std::time::Instant::now();
                let outcome = check::check(&app.http, &app.cg, &app.rpc_url, s).await;
                (status(&outcome, started.elapsed()), render(&outcome))
            }
            Kind::Address => (pill("amber", "Wallet mode is coming: paste one swap's signature for now"), String::new()),
            Kind::Neither => (pill("red", "That doesn't look like a Solana transaction signature"), String::new()),
        },
    };
    Html(layout(input.as_deref().unwrap_or(""), &status, &body))
}

enum Kind {
    Signature,
    Address,
    Neither,
}

/// Signatures are 64 bytes and addresses 32, written in base58 (no 0, O, I or l).
fn kind(s: &str) -> Kind {
    let base58 = s.chars().all(|c| c.is_ascii_alphanumeric() && !"0OIl".contains(c));
    match (base58, s.len()) {
        (true, 80..=90) => Kind::Signature,
        (true, 32..=44) => Kind::Address,
        _ => Kind::Neither,
    }
}

fn status(outcome: &Outcome, took: std::time::Duration) -> String {
    let secs = format!("{:.1}s", took.as_secs_f64());
    match outcome {
        Outcome::Swap(Card { market: Ok(_), tx_time, price_time, .. }) => pill(
            "green",
            &format!("Receipt printed · {secs} <span class=dim>(transaction {:.1}s · prices {:.1}s)</span>", tx_time.as_secs_f64(), price_time.as_secs_f64()),
        ),
        Outcome::Swap(_) => pill("amber", &format!("No recent market price · {secs}")),
        Outcome::NotSwap(_) => pill("amber", &format!("Not a swap · {secs}")),
        Outcome::Error(_) => pill("red", "Couldn't read that transaction"),
    }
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
            h += &format!(r#"<div class=row><b>NO RECENT MARKET PRICE</b></div><p class=note>{}</p>"#, esc(e));
            h += &fees(s, None);
            h += r#"<div class=stamp>NOT CHECKED</div>"#;
        }
    }
    paper(&h)
}

fn market(c: &Card, m: &Market) -> String {
    let r = &m.receipt;
    let unit = if m.step == Step::Second { "s" } else { "s, minute data" };
    let mut h = format!(r#"<div class=row><span>MARKET JUST BEFORE ({}{unit})</span></div>"#, m.age.max(1));
    for line in &m.lines {
        h += &format!(r#"<div class=row><span>{}</span></div>"#, esc(line));
    }
    for (name, address) in &m.pools {
        h += &format!(
            r#"<div class=row><span class=dim>{} pool</span><a href="https://www.geckoterminal.com/solana/pools/{}" rel=noopener target=_blank>verify ↗</a></div>"#,
            esc(name),
            esc(address)
        );
    }
    h += "<hr class=dash>";
    let headline = match r.verdict {
        Verdict::Better => format!("+{} · {:.2}% better", usd(-r.cost_usd), -r.cost_pct),
        _ => format!("{} · {:.2}%", usd(r.cost_usd), r.cost_pct),
    };
    h += &format!(r#"<div class=row><b>SWAP COST</b></div><div class=big>{headline}</div>"#);
    h += &format!(
        r#"<div class=row><span>Price wobble before swap</span><span>{:.2}%</span></div><p class=note>Differences under this can't be told apart from normal market movement.</p>"#,
        r.band_pct
    );
    h += "<hr class=dash>";
    h += &fees(&c.swap, m.sol_usd);
    if let Some(sol) = m.sol_usd {
        let total = r.cost_usd + c.swap.fee_lamports as f64 / 1e9 * sol;
        h += &row("TOTAL COST", &format!("{} · {:.2}%", usd(total), total / r.gave_usd * 100.0), "");
    }
    let (class, stamp) = match r.verdict {
        Verdict::Cost => ("cost", "COST — CHECKED"),
        Verdict::Better => ("better", "BETTER THAN MARKET"),
        Verdict::WithinNoise => ("noise", "WITHIN MARKET MOVEMENT"),
    };
    h + &format!(r#"<div class="stamp {class}">{stamp}</div>"#)
}

fn fees(s: &tx::Swap, sol_usd: Option<f64>) -> String {
    let sol = |lamports: f64| format!("{} SOL", trim(&format!("{:.9}", lamports / 1e9)));
    let in_usd = |lamports: f64| sol_usd.map(|p| usd(lamports / 1e9 * p)).unwrap_or_default();
    let fee = s.fee_lamports as f64;
    let mut h = row("NETWORK FEE", &sol(fee), &in_usd(fee));
    if s.rent_lamports > 0 {
        let rent = s.rent_lamports as f64;
        h += &row("ACCOUNT DEPOSIT", &sol(rent), "refundable");
    }
    h
}

fn row(label: &str, value: &str, sub: &str) -> String {
    let sub = if sub.is_empty() { String::new() } else { format!("<small>{sub}</small>") };
    format!(r#"<div class=row><span>{label}</span><span class=r>{value}{sub}</span></div>"#)
}

fn empty_receipt() -> String {
    paper(
        r#"<div class=row><span>SWAP</span><span>—</span></div><hr>
<div class=row><span>YOU GAVE</span><span>—</span></div><div class=row><span>YOU GOT</span><span>—</span></div><hr class=dash>
<div class=row><span>MARKET JUST BEFORE</span><span>—</span></div><hr class=dash>
<div class=row><b>SWAP COST</b><span>—</span></div><hr class=dash>
<div class=row><span>NETWORK FEE</span><span>—</span></div>
<p class=note>Paste a swap's transaction signature above to print its receipt.</p>"#,
    )
}

fn paper(inner: &str) -> String {
    format!(r#"<section class=paper><h2>S L I P C H E C K</h2>{inner}<p class=foot>Prices: CoinGecko on-chain data · Amounts: read from Solana<br>Nothing to sign · read-only</p></section>"#)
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
fn usd(x: f64) -> String {
    let digits = if x.abs() >= 10.0 { 2 } else { 4 };
    format!("${x:.digits$}")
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

fn layout(input: &str, status: &str, body: &str) -> String {
    format!(
        r#"<!doctype html><html lang=en><head><meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1">
<title>Slipcheck — what did that swap really cost you?</title>
<meta name=description content="Paste a Solana swap and get a receipt: what you gave, what you got, and what it cost versus the market price just before it.">
<link rel=preconnect href="https://fonts.googleapis.com"><link rel=preconnect href="https://fonts.gstatic.com" crossorigin>
<link href="https://fonts.googleapis.com/css2?family=Rethink+Sans:wght@400;500;700&family=IBM+Plex+Mono:wght@400;600&display=swap" rel=stylesheet>
<style>{CSS}</style></head><body><main>
<header><h1>Slipcheck</h1><p>What did that swap really cost you?</p></header>
<form method=get action="/"><input name=sig value="{value}" placeholder="Paste a swap's transaction signature" autocomplete=off spellcheck=false aria-label="Transaction signature"><button>Check</button></form>
{status}{body}
<footer>Price data by <a href="https://www.coingecko.com" rel=noopener target=_blank>CoinGecko</a> · amounts read from Solana · nothing to sign</footer>
</main></body></html>"#,
        value = esc(input)
    )
}

const CSS: &str = r#"
:root{--bg:#f5f5f5;--text:#737373;--strong:#171717;--line:#e5e7eb;--btn-bg:#171717;--btn-fg:#fafafa;--paper:#fbf8f1;--ink:#2b2a27;--dim:#8b877d;--cost:#b3261e;--better:#1f7a4d;--noise:#6b6b6b;--amber:#b7791f}
@media (prefers-color-scheme:dark){:root{--bg:#171717;--text:#a1a1a1;--strong:#fafafa;--line:#374151;--btn-bg:#fafafa;--btn-fg:#171717}}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--text);font:16px/1.5 "Rethink Sans",system-ui,sans-serif}
main{max-width:460px;margin:0 auto;padding:32px 16px 48px}
header h1{margin:0;color:var(--strong);font-size:32px;font-weight:700}
header p{margin:4px 0 24px}
form{display:flex;gap:8px;margin-bottom:16px}
input{flex:1;min-width:0;padding:11px 16px;border:1px solid var(--line);border-radius:9999px;background:transparent;color:var(--strong);font:inherit;font-size:14px}
button{padding:11px 20px;border:0;border-radius:9999px;background:var(--btn-bg);color:var(--btn-fg);font:inherit;font-size:14px;font-weight:500;cursor:pointer}
.pill{display:inline-flex;align-items:center;gap:8px;margin:0 0 16px;padding:6px 12px;border:1px solid var(--line);border-radius:9999px;font-size:14px;color:var(--strong)}
.pill .dim{color:var(--text)}
.dot{width:8px;height:8px;border-radius:50%;background:currentColor}
.green .dot{background:#1f9d55}.amber .dot{background:#d69e2e}.red .dot{background:#e53e3e}
.paper{background:var(--paper);color:var(--ink);font:14px/1.6 "IBM Plex Mono",ui-monospace,monospace;padding:24px 20px;border-radius:8px}
.paper h2{margin:0 0 16px;text-align:center;font-size:15px;font-weight:600;letter-spacing:.1em}
.row{display:flex;justify-content:space-between;gap:12px}
.row .r{text-align:right}
.row small{display:block;color:var(--dim)}
.paper a{color:var(--ink)}
.dim,.note{color:var(--dim)}
.note{margin:4px 0;font-size:12px}
hr{border:0;border-top:1px solid var(--ink);margin:12px 0}
hr.dash{border-top:1px dashed var(--dim)}
.big{font-size:22px;font-weight:600;margin:4px 0 8px}
.stamp{margin:20px auto 4px;width:max-content;padding:6px 14px;border:2px solid var(--noise);color:var(--noise);font-weight:600;letter-spacing:.05em;transform:rotate(-3deg)}
.stamp.cost{border-color:var(--cost);color:var(--cost)}
.stamp.better{border-color:var(--better);color:var(--better)}
.foot{margin:20px 0 0;text-align:center;font-size:11px;color:var(--dim)}
footer{margin-top:24px;font-size:12px;text-align:center}
footer a{color:inherit}
"#;

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn outside_text_is_escaped() {
        assert_eq!(esc(r#"<b>"x"&'"#), "&lt;b&gt;&quot;x&quot;&amp;&#39;");
    }
}

