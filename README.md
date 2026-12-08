<div align="center">

# slipcheck_

**Paste a Solana swap. See whether you got a better, worse or fair price than the market just before it.**

[**slipcheck.fyi**](https://slipcheck.fyi) · [Try the example swap](https://slipcheck.fyi/?sig=2vFnooFRaNm9bZa3iNuyuMcc7BNfXXMu752RiL2BwsYtEuPh7hvmJhf8i2c7YenTTtwQCgRLatcetk6PL8S1A6gr)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/receipt-desktop-dark.png">
  <img alt="A Slipcheck receipt for a $2 SOL to USDC swap made in Phantom, 0.86% worse than the market, which is Phantom's 0.85% fee" src="docs/receipt-desktop-light.png">
</picture>

</div>

- **Read-only.** Paste a signature or a wallet address. Nothing to connect or sign.
- **Each swap is looked up once.** Anyone who checks it after gets the receipt instantly.
- **Wallet mode.** A wallet's last 20 swaps, with a summary on top.
- **Every number can be checked.** Each receipt links to the transaction and to the pool it was priced from.

<p align="center">
  <img alt="The same receipt on a phone" src="docs/receipt-mobile.png" width="260">
  &nbsp;&nbsp;
  <img alt="Wallet mode, a summary of a wallet's swaps" src="docs/wallet-mobile.png" width="260">
</p>

## Why I built it

Slipcheck started as a rough idea from brainstorming simple, useful Solana builds. Explorers tell you what happened in a swap, but not how well it went or what it cost you on top (platform fees, priority fees, account rent), unless you dig on-chain yourself.

The hackathon gave me the chance to go after it. The Trading & Financial Markets track lists as an example "Execution-quality report. For a wallet's swaps, compare each fill with the market price at that moment and total the hidden cost of slippage. Data: wallet trades, pool trades, OHLCV." That was close to what I had drafted, so the real question was whether a usable product could be built in two weeks.

It matches the example point for point.

- **Each fill against the market at that moment.** Every swap is measured against the last market price before it, from second-by-second candles.
- **The hidden cost, totalled.** The wallet summary adds up every swap against the market. Fees nobody mentioned show up on their own (Phantom's 0.85%, a trading bot's 10%).
- **The data.** The wallet's trades come from Solana, the pools and OHLCV from CoinGecko.

## How it works

The price moves every second, so Slipcheck compares what you got with the market just before your swap, and only gives a verdict when the difference is bigger than the market's own movement.

1. **Range.** How far the price moved (lowest to highest) in the 15 seconds before the swap.
2. **Difference.** What you got against what you gave at the last market price.
3. **Difference within the range?** → **fair price.** Can't be told apart from normal movement.
4. **Difference beyond the range?** → **worse** or **better than market**, by its sign.

The range has no direction on purpose. It's a margin of error, like ±1 cm on a ruler. A 2 cm gap clears it, a 0.5 cm gap doesn't.

**A receipt shows** what you gave and got, the market price and its pool, the swap against the market in $ and %, and the network and priority fees. Fees are shown apart and never added in, because they pay for using Solana, not for the trade. SOL paid to open a new account is a deposit, not a cost, and gets its own line.

**Example.** The [$2 SOL → USDC swap made in Phantom](https://slipcheck.fyi/?sig=2vFnooFRaNm9bZa3iNuyuMcc7BNfXXMu752RiL2BwsYtEuPh7hvmJhf8i2c7YenTTtwQCgRLatcetk6PL8S1A6gr) comes out **0.86% worse than the market**. Phantom states a 0.85% swap fee. Slipcheck wasn't told about it.

### How Solana is used

- **One swap.** `getTransaction` on any Solana RPC. Slipcheck reads the signer's SOL and token balances before and after, and the fee. A swap is exactly one asset out and one in. Anything else is explained, not priced.
- **A wallet.** Helius's `getTransactionsForAddress`, newest first, successful only, from 1 May 2026. Up to 300 transactions are read to find 20 swaps the wallet signed.
- Nothing is ever signed or sent.

### How the CoinGecko API is used

All prices come from CoinGecko's on-chain API, credited on every receipt.

- **Pool.** `/onchain/networks/solana/tokens/{token}/pools`. A token is priced from its best pool with at least $10,000 of liquidity, paired with SOL, USDC or USDT. If both tokens share one deep pool (at least half the liquidity of the token's deepest), that pool's own rate is used.
- **Price.** `/onchain/networks/solana/pools/{pool}/ohlcv/second`, the last candle closed before the swap, at most 60 s old. If the pool didn't trade that minute, minute candles at most 2 min old, with a 2 min range.
- USDC and USDT count as $1 unless more than 2% off. Their on-chain price is worked out through SOL pools, so it picks up SOL's wobble (seen at $1.0034, moving 0.8% in 15 s). Using that would invent costs on stablecoin swaps, so the peg is trusted unless the market shows a real break.

## How it was tested

Getting the reads right took most of the work. CoinGecko's history only goes back to 1 May 2026, not as far as I expected. Pool data had traps. Wash-traded pools showed millions in "volume" with almost no liquidity, thin pools quoted stale prices, and wrapped SOL's default price came from a pool that traded every 10–70 minutes. Deciding from on-chain data alone what counts as a swap took days of iterating.

The first full run was wildly off. One transfer read as +369 billion %, and dust swaps as up to 700% better than market. Each case was traced by hand. Bots move their trade through accounts the wallet doesn't own, tips to landing services were being read as the price, and deposits for new accounts were counted as cost. Every fix came from what a swap physically is (only what the wallet itself gave and got, deposits aren't costs, under $0.01 is noise, no real swap is 50% off the market), never from tuning the numbers.

The rules were built and corrected on about 25 earlier swaps, then frozen and tested on 97 real transactions they had never seen, gathered on 6 Dec 2026. That's 10 swaps each from Jupiter, Phantom, Orca, Raydium (AMM, CPMM, CLMM), Meteora DLMM and a USDC/USDT pool, 7 large swaps, and 10 transactions that aren't swaps.

| What was tested                          | Result                                                                                  |
| ---------------------------------------- | --------------------------------------------------------------------------------------- |
| Swap or not                              | Right on all 97 (one label in the set was wrong, a bot's transaction Slipcheck refuses) |
| Phantom's stated 0.85% fee               | Measured **0.86%** (median of its 7 priced swaps)                                       |
| A fee Slipcheck didn't know about        | A trading bot's **10%** fee caught (−10.1%)                                             |
| Big swaps on busy pools                  | Fair price, as expected                                                                 |
| Bot transactions                         | Most refused; 2 of 87 swaps are partial bot trades that read as small swaps             |
| Can price movement alone fake a verdict? | About **1 moment in 20**, always tiny (around 0.1%)                                     |

The last row is a separate test. At 500 random moments with no swap, on the deep SOL/USDC pool, the price's own movement cleared the range 26 times (5.2%), and only just. Phantom's fee is about 10 times the usual range, so results that size aren't in doubt. Results of 0.1–0.2% are.

## Speed

Measured on the live site.

| Check                   | Time                                           |
| ----------------------- | ---------------------------------------------- |
| One swap, first check   | about 2 s                                      |
| A wallet's 20 swaps     | depends on its tokens; the page shows the time |
| Anything checked before | instant                                        |

Reading the transaction takes about 0.1 s. The rest is CoinGecko, about a second per call and 1–3 calls in a row per swap. A wallet's swaps, and each token's top 3 pools, are priced at the same time.

**Each swap is looked up once.** Finished receipts are kept on the server and shared, so whoever checks a swap first does the waiting and everyone after gets it instantly. Only results that can't change are kept; a missing price is looked up again. Slipcheck stores nothing about who checked what, and its logs hold no signatures or wallets. The cache holds up to 5,000 receipts and empties on restart.

Still to come, remembering when a token has no usable pool, and sending fewer SOL/USDC requests at once.

## Limits

- **Prices start on 1 May 2026.** CoinGecko's Solana history starts then, even for pools that are years old. Older swaps get a clear message. Raydium's SOL/USDC pool has traded since 2021, yet CoinGecko dates it to 1 May 2026 and its oldest daily price is 30 April 2026.

  ```sh
  export COINGECKO_API_KEY=$(grep '^COINGECKO_API_KEY=' .env | cut -d= -f2- | tr -d '"')
  API=https://pro-api.coingecko.com/api/v3/onchain/networks/solana/pools/58oQChx4yWmvKdwLLZzBi4ChoCc2fqCUWBkwMihLYQo2

  curl -s "$API" -H "x-cg-pro-api-key: $COINGECKO_API_KEY" | jq '.data.attributes | {name, pool_created_at}'
  # one request returns about six months of days, so ask for the days before 9 June
  curl -s "$API/ohlcv/day?limit=1000&before_timestamp=$(date -ud 2026-06-09 +%s)" \
    -H "x-cg-pro-api-key: $COINGECKO_API_KEY" | jq '.data.attributes.ohlcv_list | length, (.[-1][0] | todate)'
  ```

  <img alt="Terminal output, pool_created_at 2026-05-01, and 41 daily candles with the oldest on 2026-04-30" src="docs/history-start.png" width="640">

- **Some swaps can't be priced, and the receipt says why.** It's almost always a new token with no real market yet. The reasons, most common first.
  - no pool with $10,000 of liquidity (mostly new pump.fun tokens)
  - no trade close enough to the swap
  - worth under $0.01
  - more than 50% from the market (usually a bot's partial trade)

  About a third of the test swaps had no usable price. In wallet mode, transactions that aren't swaps don't count toward the 20.

- **Differences around 0.1% are uncertain.** That's why "fair price" exists.
- **Tips count as cost.** A tip to a landing service is a plain SOL transfer, indistinguishable from an app fee.
- **Partial bot trades** can look like small swaps (2 of 87 in the test set). Telling them apart means reading each program's instructions.
- **A front-run in the second before your swap** is already in the market price, so it can't be seen.

## What each message means

| Message                    | Meaning                                                                                                  |
| -------------------------- | -------------------------------------------------------------------------------------------------------- |
| WORSE / BETTER THAN MARKET | The difference is bigger than the market's movement                                                      |
| FAIR PRICE                 | The difference is within the market's movement                                                           |
| NOT A SWAP                 | Assets only left or only arrived, nothing moved, the transaction failed, or more than two assets changed |
| NO RECENT MARKET PRICE     | No pool with enough liquidity traded close to the swap. For a swap minutes old, try again shortly        |
| PRICES UNAVAILABLE         | CoinGecko couldn't be reached. Try again in a moment                                                     |
| TOO SMALL TO CHECK         | Worth under $0.01, where a tip or rounding outweighs it                                                  |
| NOT ONE CLEAR SWAP         | More than 50% from the market, which no real swap gets. Usually part of a bot's trade                    |
| NO SWAPS FOUND             | No simple swaps by the wallet since 1 May 2026                                                           |
| COULDN'T READ IT           | The RPC didn't return the transaction                                                                    |

## Run it yourself

You need Rust, a Solana RPC URL and a CoinGecko Pro API key (built and tested on the Analyst plan).

```sh
git clone https://github.com/Lightx0x/slipcheck && cd slipcheck
cp .env.example .env        # add RPC_URL and COINGECKO_API_KEY
cargo run --release         # http://127.0.0.1:3000
```

Single swaps work with any Solana RPC. **Wallet checks need Helius** for `getTransactionsForAddress`.

Or check swaps from the terminal, without the website.

```sh
./target/release/slipcheck <signature> [<signature>...]
```

## Built with

Rust · axum · tokio · reqwest · [CoinGecko on-chain API](https://www.coingecko.com/en/api) · [Helius](https://www.helius.dev). About 1,500 lines, server-rendered, no JavaScript framework.

## Licence

[Apache-2.0](LICENSE)
