mod check;
mod price;
mod receipt;
mod rpc;
mod tx;
mod web;

use check::Outcome;
use std::sync::Arc;

/// `slipcheck` serves the website on BIND_ADDR. `slipcheck <signature | fixture.json>...`
/// prints receipts in the terminal instead (several in one run share the pool cache).
#[tokio::main]
async fn main() {
    // .env wins over the shell: an old key exported earlier must never shadow the file.
    dotenvy::dotenv_override().ok();
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| fail(&format!("{k} missing from .env")));
    let http = reqwest::Client::new();
    let (rpc_url, cg_key) = (env("RPC_URL"), env("COINGECKO_API_KEY"));
    // The RPC URL usually ends in the provider key (`?api-key=...`): hide the URL and each part.
    let mut secrets = vec![rpc_url.clone(), cg_key.clone()];
    secrets.extend(rpc_url.split(['?', '&', '=', '/']).filter(|p| p.len() >= 20).map(String::from));
    let app = Arc::new(web::App { cg: price::CoinGecko::new(http.clone(), cg_key), http, rpc_url, secrets, done: Default::default() });

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        let addr = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:3000".into());
        let listener = tokio::net::TcpListener::bind(&addr).await.unwrap_or_else(|e| fail(&format!("can't listen on {addr}: {e}")));
        println!("Slipcheck on http://{addr}");
        axum::serve(listener, web::router(app)).await.unwrap_or_else(|e| fail(&e.to_string()));
        return;
    }
    for arg in &args {
        print(check::check(&app.http, &app.cg, &app.rpc_url, arg).await, arg);
        println!();
    }
}

fn print(outcome: Outcome, arg: &str) {
    let c = match outcome {
        Outcome::Swap(c) => c,
        Outcome::NotSwap(reason) => {
            println!("{}: {reason}", short(arg));
            return println!("RESULT\t{arg}\tnot_swap\t{}", reason.replace(['\t', '\n'], " "));
        }
        Outcome::Error(e) => {
            println!("{}: {e}", short(arg));
            return println!("RESULT\t{arg}\terror\t{}", e.replace(['\t', '\n'], " "));
        }
    };
    let s = &c.swap;
    println!("swap  {}", short(&s.signature));
    println!("gave  {} {}", s.gave.ui(), c.gave_symbol);
    println!("got   {} {}", s.got.ui(), c.got_symbol);
    println!("fee   {} lamports · rent {} lamports", s.fee_lamports, s.rent_lamports);
    match &c.market {
        Ok(m) => {
            for line in &m.lines {
                println!("price {line}  ({:?} candle, {}s before)", m.step, m.age);
            }
            let r = &m.receipt;
            println!("value gave ${:.4} · got ${:.4}", r.gave_usd, r.got_usd);
            println!("=>    {r}");
        }
        Err(e) => println!("price {e}"),
    }
    println!("time  tx {:?} · prices {:?}", c.tx_time, c.price_time);
    result(&c, arg);
}

/// One tab-separated line per check, for scripts that run many (the test set). The
/// difference is signed from the swapper's side: minus = got less than market.
fn result(c: &check::Card, arg: &str) {
    let s = &c.swap;
    let (verdict, diff, range, age, step) = match &c.market {
        Ok(m) => (format!("{:?}", m.receipt.verdict), format!("{:.4}", -m.receipt.cost_pct), format!("{:.4}", m.receipt.band_pct), m.age.to_string(), format!("{:?}", m.step)),
        Err(e) => {
            let kind = if e.contains("CoinGecko unreachable") {
                "PricesDown"
            } else if e.starts_with(check::TOO_SMALL) {
                "TooSmall"
            } else if e.starts_with(check::NOT_ONE_SWAP) {
                "NotOneSwap"
            } else {
                "Unpriced"
            };
            (kind.to_string(), String::new(), String::new(), String::new(), String::new())
        }
    };
    println!(
        "RESULT\t{arg}\tswap\t{verdict}\t{diff}\t{range}\t{age}\t{step}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        s.signature, c.gave_symbol, s.gave.ui(), s.gave.mint, c.got_symbol, s.got.ui(), s.got.mint,
        s.base_fee(), s.priority_fee(), s.rent_lamports, c.tx_time.as_millis(), c.price_time.as_millis()
    );
}

fn short(sig: &str) -> String {
    if sig.len() > 12 { format!("{}…{}", &sig[..6], &sig[sig.len() - 4..]) } else { sig.to_string() }
}

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}
