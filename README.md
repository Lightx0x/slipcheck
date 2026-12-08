<div align="center">

# slipcheck_

**Paste a Solana swap to see if you got a better, worse or fair price than the market just before it.**

[**slipcheck.fyi**](https://slipcheck.fyi) · [Try the example swap](https://slipcheck.fyi/?sig=2vFnooFRaNm9bZa3iNuyuMcc7BNfXXMu752RiL2BwsYtEuPh7hvmJhf8i2c7YenTTtwQCgRLatcetk6PL8S1A6gr)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/receipt-desktop-dark.png">
  <img alt="A Slipcheck receipt for a $2 SOL to USDC swap made in Phantom, 0.86% worse than the market, which is Phantom's 0.85% fee" src="docs/receipt-desktop-light.png">
</picture>

</div>

- **Read-only.** Paste a signature or a wallet. Nothing to connect or sign.
- **Each swap is looked up once.** Later checks are instant.
- **Wallet mode.** A wallet's last 5 swaps, with a summary on top.
- **Every number can be checked.** Each receipt links to its transaction and pool.

<p align="center">
  <img alt="The same receipt on a phone" src="docs/receipt-mobile.png" width="260">
  &nbsp;&nbsp;
  <img alt="Wallet mode, a summary of a wallet's swaps" src="docs/wallet-mobile.png" width="260">
</p>

**Contents** · [Why Slipcheck](#why-slipcheck) · [How it works](#how-it-works) · [How it was tested](#how-it-was-tested) · [How fast is it](#how-fast-is-it) · [Limits](#limits) · [What each message means](#what-each-message-means) · [Run it yourself](#run-it-yourself)

## Why Slipcheck

Explorers show what happened in a swap, not how well it went or what it cost on top (platform fees, priority fees, account rent). Slipcheck matches an example in the [CoinGecko Long Tail hackathon's Trading & Financial Markets track](https://superteam.fun/earn/listing/long-tail-trading-and-financial-markets-with-coingecko-data).

<p align="center">
  <img alt="The track's example idea, an execution-quality report for a wallet's swaps" src="docs/coingecko-longtail-example.png" width="640">
</p>

- **Each fill against the market at that moment.** Every swap against the last market price before it.
- **The hidden cost, totalled.** The wallet summary adds it up, including fees nobody mentioned (Phantom's 0.85%, a trading bot's 10%).
- **The data.** Trades from Solana, pools and OHLCV from CoinGecko.

## How it works

1. **Range.** How far the price moved, lowest to highest, in the 15 seconds before the swap.
2. **Difference.** What you got against what you gave, at the last market price.
3. **Within the range** → **fair price.** Can't be told apart from normal movement.
4. **Beyond the range** → **worse** or **better than market**, by its sign.

The range is a margin of error, measured fresh for every swap. Network and priority fees are shown apart from the result.

**Example.** The [$2 SOL → USDC swap made in Phantom](https://slipcheck.fyi/?sig=2vFnooFRaNm9bZa3iNuyuMcc7BNfXXMu752RiL2BwsYtEuPh7hvmJhf8i2c7YenTTtwQCgRLatcetk6PL8S1A6gr) comes out **0.86% worse than the market**. Phantom's stated swap fee is 0.85%, and Slipcheck was never told.

### How Solana is used

- **One swap.** `getTransaction` on any Solana RPC. The signer's balances before and after, plus the fee. One asset out and one in is a swap; anything else is explained, not priced.
- **A wallet.** Helius's `getTransactionsForAddress`, from 1 May 2026, reading up to 300 transactions to find the wallet's last 5 swaps.
- Nothing is ever signed or sent.

### How the CoinGecko API is used

Every price comes from CoinGecko's on-chain API, credited on each receipt. Its second-by-second pool candles make a 15-second check possible.

- **Pool.** `/onchain/networks/solana/tokens/{token}/pools`. The token's best pool with $10,000+ liquidity, paired with SOL, USDC or USDT, or both tokens' shared deep pool.
- **Price.** `/onchain/networks/solana/pools/{pool}/ohlcv/second`, the last candle before the swap, at most 60 s old (minute candles for quiet pools).
- **Stablecoins.** USDC and USDT count as $1 unless more than 2% off, since their on-chain price picks up SOL's movement.

## How it was tested

The first full run was wildly off (one transfer read as +369 billion %). Each case was traced to a real cause, like wash-traded pools, bots and account deposits, and fixed from what a swap physically is, not by tuning the numbers.

The rules were built on about 25 swaps, then frozen and tested on 97 real transactions they had never seen, across Jupiter, Phantom, Orca, Raydium, Meteora, large swaps and non-swaps.

| What was tested                          | Result                                              |
| ---------------------------------------- | --------------------------------------------------- |
| Swap or not                              | Right on all 97 (one label in the set was wrong)    |
| Phantom's stated 0.85% fee               | Measured **0.86%** (median of 7 swaps)              |
| A fee Slipcheck didn't know about        | A trading bot's **10%** fee caught                  |
| Big swaps on busy pools                  | Fair price, as expected                             |
| Bot transactions                         | Most refused. 2 of 87 still read as small swaps     |
| Can price movement alone fake a verdict? | About **1 moment in 20**, always tiny (around 0.1%) |

The last row tested 500 random moments with no swap. Phantom's fee is about 10 times the usual range, so results that size aren't in doubt.

## How fast is it

| Check                   | Time                                   |
| ----------------------- | -------------------------------------- |
| One swap, first check   | about 2 s                              |
| A wallet's last 5 swaps | a few seconds, depending on its tokens |
| Anything checked before | instant                                |

Most of the wait is price lookups, about a second each. Finished receipts are shared, so whoever checks a swap first does the waiting and everyone after gets it instantly. Slipcheck stores nothing about who checked what.

## Limits

- **Swaps from 1 May 2026,** when CoinGecko's on-chain Solana history begins, even for older pools. Checked with Raydium's SOL/USDC pool.

  ```sh
  export COINGECKO_API_KEY=$(grep '^COINGECKO_API_KEY=' .env | cut -d= -f2- | tr -d '"')
  API=https://pro-api.coingecko.com/api/v3/onchain/networks/solana/pools/58oQChx4yWmvKdwLLZzBi4ChoCc2fqCUWBkwMihLYQo2

  curl -s "$API" -H "x-cg-pro-api-key: $COINGECKO_API_KEY" | jq '.data.attributes | {name, pool_created_at}'
  # one request returns about six months of days, so ask for the days before 9 June
  curl -s "$API/ohlcv/day?limit=1000&before_timestamp=$(date -ud 2026-06-09 +%s)" \
    -H "x-cg-pro-api-key: $COINGECKO_API_KEY" | jq '.data.attributes.ohlcv_list | length, (.[-1][0] | todate)'
  ```

  <img alt="Terminal output, pool_created_at 2026-05-01, and 41 daily candles with the oldest on 2026-04-30" src="docs/history-start.png" width="640">

- **Some swaps can't be priced, and the receipt says why.** Mostly new tokens with no real market yet.
  - no pool with $10,000 of liquidity (mostly new pump.fun tokens)
  - no trade close enough to the swap
  - worth under $0.01
  - more than 50% from the market (usually a bot's partial trade)
- **Differences around 0.1% are uncertain.** That's why "fair price" exists.
- **Tips count as cost.** A tip to a landing service looks the same as an app fee.
- **Partial bot trades** can look like small swaps.
- **A front-run just before your swap** is already in the market price.

## What each message means

| Message                    | Meaning                                                                          |
| -------------------------- | -------------------------------------------------------------------------------- |
| WORSE / BETTER THAN MARKET | The difference is bigger than the market's movement                              |
| FAIR PRICE                 | The difference is within the market's movement                                   |
| NOT A SWAP                 | A transfer, a failed transaction, or more than two assets changed                |
| NO RECENT MARKET PRICE     | No deep pool traded close to the swap. For a very recent swap, try again shortly |
| PRICES UNAVAILABLE         | CoinGecko couldn't be reached. Try again in a moment                             |
| TOO SMALL TO CHECK         | Worth under $0.01, where a tip or rounding outweighs it                          |
| NOT ONE CLEAR SWAP         | More than 50% from the market, which no real swap gets                           |
| NO SWAPS FOUND             | No simple swaps by the wallet since 1 May 2026                                   |
| COULDN'T READ IT           | The RPC didn't return the transaction                                            |

## Run it yourself

You need Rust, a Solana RPC URL (Helius for wallet checks) and a CoinGecko Pro API key.

```sh
git clone https://github.com/Lightx0x/slipcheck && cd slipcheck
cp .env.example .env        # add RPC_URL and COINGECKO_API_KEY
cargo run --release         # http://127.0.0.1:3000
./target/release/slipcheck <signature>   # or check from the terminal
```

## Built with

Rust · axum · tokio · reqwest · [CoinGecko on-chain API](https://www.coingecko.com/en/api) · [Helius](https://www.helius.dev). Server-rendered, no JavaScript framework.

## Licence

[Apache-2.0](LICENSE)
