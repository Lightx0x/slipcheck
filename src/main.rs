mod price;
mod rpc;
mod tx;

use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Temporary CLI: `slipcheck <signature>` (live) or `slipcheck <file.json>` (offline fixture).
#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();
    let arg = std::env::args().nth(1).expect("usage: slipcheck <signature | fixture.json>");
    let http = reqwest::Client::new();
    let start = Instant::now();

    let body = if arg.ends_with(".json") {
        std::fs::read_to_string(&arg).expect("can't read fixture")
    } else {
        let rpc_url = std::env::var("RPC_URL").expect("RPC_URL missing from .env");
        rpc::get_transaction(&http, &rpc_url, &arg).await.unwrap_or_else(|e| fail(&e))
    };
    let t_tx = start.elapsed();

    let swap = match tx::parse(&body).unwrap_or_else(|e| fail(&e)).swap() {
        Ok(s) => s,
        Err(reason) => fail(&reason.to_string()),
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    println!("when  block time {} ({:.1} days ago)", swap.block_time, (now - swap.block_time) as f64 / 86_400.0);
    println!("gave  {} {}", swap.gave.ui(), swap.gave.mint);
    println!("got   {} {}", swap.got.ui(), swap.got.mint);
    println!("fee   {} lamports   rent {} lamports", swap.fee_lamports, swap.rent_lamports);

    let key = std::env::var("COINGECKO_API_KEY").expect("COINGECKO_API_KEY missing from .env");
    let cg = price::CoinGecko::new(http, key);
    let (gave, got) = tokio::join!(cg.price_before(&swap.gave.mint, swap.block_time), cg.price_before(&swap.got.mint, swap.block_time));
    let t_prices = start.elapsed();

    for (leg, priced) in [(&swap.gave, gave), (&swap.got, got)] {
        match priced {
            Ok((pool, c)) => println!(
                "price {} via {} ({} side, ${:.0} liquidity now): ${} close, {}s before the swap, worth ${:.4}",
                &leg.mint[..4], pool.name, pool.side, pool.liquidity_usd, c.close, swap.block_time - (c.t + 60), leg.ui() * c.close
            ),
            Err(e) => println!("price {}: {e}", &leg.mint[..4]),
        }
    }
    println!("time  tx {:?} · prices {:?} · total {:?}", t_tx, t_prices - t_tx, start.elapsed());
}

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}
