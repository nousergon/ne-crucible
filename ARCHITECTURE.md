# Architecture

One row per module. A new module adds its row.

| Module | The one thing it owns |
| --- | --- |
| `src/main.rs` | Start the program, log one JSON line per key step with the run id, and exit 1 on failure |
| `src/lib.rs` | The program's name and its error type |
| `src/portfolio.rs` | The rules that turn alphas and the book held into the next book |
| `src/rankings.rs` | The universe cut: which names the book may hold, ranked from the features |
| `src/session.rs` | The day's inputs to the portfolio: the model's alphas, the cut's eligibility and the stance caps |
| `src/model.rs` | The two files shared with the Python model: the features it reads and the scores it writes back |
| `src/collected.rs` | Selecting a day's publication and reading its listed price history from a local copy of ne-data's store |
| `src/features.rs` | The day's feature table, built from prices and company records exactly as Crucible builds it |
| `src/funds.rs` | Counting, from the 13F reports, the funds that raised and cut their holding of each CUSIP |
| `src/solve.rs` | The one call to the optimizer: the best weights inside the limits |
| `src/hard_risk.rs` | The hard-risk rules: loss floor, drawdown ladder and re-entry lockout, from the broker's facts |
| `src/calendar.rs` | NYSE trading days, from a fixed table of holidays |
| `src/risk.rs` | How the names' returns move together (Ledoit-Wolf shrunk covariance) |
| `src/settings.rs` | Reading the strategy's settings and cost model; refusing a value that isn't built |
| `src/orders.rs` | From weights to whole shares: what to sell and buy, in which order, and when to refuse |
| `src/small_order.rs` | The one small order on a day without any |
| `src/timing.rs` | Whether now is a good moment for an order, and why |
| `src/trading_day.rs` | The orders of a day, minute by minute, and the money that buys may spend |
| `src/broker/mod.rs` | What a trading day needs of a broker, and the key that tells our orders apart |
| `src/broker/ib.rs` | An account at Interactive Brokers, read through its gateway |
| `src/broker/pretend.rs` | A broker that is only pretended, for tests and for days on which nothing may be sent |
| `src/broker/protect.rs` | Ending our stops before a sell and carrying out the new stop plan against the broker |
| `src/broker/summary.rs` | What each of the day's orders became, and what waiting for a good moment cost or saved |
| `src/stops.rs` | Which stops at the broker to cancel and to place |
| `src/recorded.rs` | Reading a recorded day of Crucible, sharing the Parquet price-row mapping, and comparing a book built here with its recorded one |

The next collected-input change will wire `collected::newest` and `collected::bars` into the feature builder once
company inputs from ne-data are available. The recorded-day commands still use recorded inputs.

The trading-runner change will call `broker::protect::free` before sending a sell and `broker::protect::protect`
to restore protection afterwards. That runner reports protection faults and names still needing a stop. The account
command remains read-only. `Broker::place` refuses a reused order key atomically, so overlapping protection runs
cannot place the same stop twice.
