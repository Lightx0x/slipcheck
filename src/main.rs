mod price;
mod rpc;
mod tx;

use std::time::Instant;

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
    println!("gave  {} {}", swap.gave.ui(), swap.gave.mint);
    println!("got   {} {}", swap.got.ui(), swap.got.mint);
    println!("fee   {} lamports   rent {} lamports", swap.fee_lamports, swap.rent_lamports);

    let key = std::env::var("COINGECKO_API_KEY").expect("COINGECKO_API_KEY missing from .env");
    let cg = price::CoinGecko::new(http, key);
    let (p_gave, p_got) = tokio::join!(cg.pool(&swap.gave.mint), cg.pool(&swap.got.mint));
    let t_pool = start.elapsed();
    let (p_gave, p_got) = (p_gave.unwrap_or_else(|e| fail(&e)), p_got.unwrap_or_else(|e| fail(&e)));

    let (c_gave, c_got) = tokio::join!(cg.candles(&p_gave, swap.block_time, 5), cg.candles(&p_got, swap.block_time, 5));
    let t_candles = start.elapsed();

    for (leg, pool, candles) in [(&swap.gave, &p_gave, c_gave), (&swap.got, &p_got, c_got)] {
        let candles = candles.unwrap_or_else(|e| fail(&e));
        // The newest candle that had fully closed (start + 60 s) before the swap.
        match candles.iter().find(|c| c.t + 60 <= swap.block_time) {
            Some(c) => println!(
                "price {} via {} ({} side, ${:.0} liquidity): ${} close, {}s before the swap, worth ${:.4}",
                &leg.mint[..4], pool.name, pool.side, pool.liquidity_usd, c.close, swap.block_time - (c.t + 60), leg.ui() * c.close
            ),
            None => println!("price {}: no closed candle before the swap", &leg.mint[..4]),
        }
    }
    println!(
        "time  tx {:?} · pools {:?} · candles {:?} · total {:?}",
        t_tx, t_pool - t_tx, t_candles - t_pool, start.elapsed()
    );
}

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}
