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
    dotenvy::dotenv().ok();
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| fail(&format!("{k} missing from .env")));
    let http = reqwest::Client::new();
    let app = Arc::new(web::App { cg: price::CoinGecko::new(http.clone(), env("COINGECKO_API_KEY")), http, rpc_url: env("RPC_URL"), done: Default::default() });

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
        Outcome::NotSwap(reason) => return println!("{}: {reason}", short(arg)),
        Outcome::Error(e) => return println!("{}: {e}", short(arg)),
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
}

fn short(sig: &str) -> String {
    if sig.len() > 12 { format!("{}…{}", &sig[..6], &sig[sig.len() - 4..]) } else { sig.to_string() }
}

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}
