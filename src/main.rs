mod price;
mod receipt;
mod rpc;
mod tx;

use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Temporary CLI: `slipcheck <signature | fixture.json>...`. Several signatures in one run
/// share the pool cache, so the second check shows the warm timings.
#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        fail("usage: slipcheck <signature | fixture.json>...");
    }
    let http = reqwest::Client::new();
    let key = std::env::var("COINGECKO_API_KEY").unwrap_or_else(|_| fail("COINGECKO_API_KEY missing from .env"));
    let cg = price::CoinGecko::new(http.clone(), key);
    for arg in &args {
        check(&http, &cg, arg).await;
        println!();
    }
}

async fn check(http: &reqwest::Client, cg: &price::CoinGecko, arg: &str) {
    let start = Instant::now();
    let body = if arg.ends_with(".json") {
        std::fs::read_to_string(arg).unwrap_or_else(|e| fail(&format!("can't read {arg}: {e}")))
    } else {
        let rpc_url = std::env::var("RPC_URL").unwrap_or_else(|_| fail("RPC_URL missing from .env"));
        rpc::get_transaction(http, &rpc_url, arg).await.unwrap_or_else(|e| fail(&e))
    };
    let t_tx = start.elapsed();

    let swap = match tx::parse(&body).unwrap_or_else(|e| fail(&e)).swap() {
        Ok(s) => s,
        Err(reason) => return println!("{}: {reason} · {:?}", short(arg), start.elapsed()),
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    println!("swap  {} · {:.1} days ago", short(&swap.signature), (now - swap.block_time) as f64 / 86_400.0);
    println!("gave  {} {}", swap.gave.ui(), swap.gave.mint);
    println!("got   {} {}", swap.got.ui(), swap.got.mint);
    println!("fee   {} lamports · rent {} lamports", swap.fee_lamports, swap.rent_lamports);

    let (gave, got) = tokio::join!(cg.price_before(&swap.gave.mint, swap.block_time), cg.price_before(&swap.got.mint, swap.block_time));
    let t_prices = start.elapsed();

    for (leg, priced) in [(&swap.gave, &gave), (&swap.got, &got)] {
        match priced {
            Ok(r) => println!(
                "price {}: ${} via {} ({}, ${:.0} liquidity), {:?} candle closed {}s before, market moved {:.3}%",
                &leg.mint[..4], r.candle.close, r.pool.name, r.pool.side, r.pool.liquidity_usd, r.step, r.age, r.band * 100.0
            ),
            Err(e) => println!("price {}: {e}", &leg.mint[..4]),
        }
    }
    if let (Ok(g), Ok(r)) = (&gave, &got) {
        let receipt = receipt::receipt(swap.gave.ui(), g, swap.got.ui(), r);
        println!("value gave ${:.4} · got ${:.4}", receipt.gave_usd, receipt.got_usd);
        println!("=>    {receipt}");
    }
    println!("time  tx {:?} · prices {:?} · total {:?}", t_tx, t_prices - t_tx, start.elapsed());
}

fn short(sig: &str) -> String {
    if sig.len() > 12 { format!("{}…{}", &sig[..6], &sig[sig.len() - 4..]) } else { sig.to_string() }
}

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}
