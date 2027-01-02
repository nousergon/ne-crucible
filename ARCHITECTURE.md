# Architecture

One row per module. A new module adds its row.

| Module | The one thing it owns |
| --- | --- |
| `src/main.rs` | Start the program, log one JSON line per key step with the run id, and exit 1 on failure |
| `src/lib.rs` | The program's name, its error type, the shared JSON object reader and the lock that keeps two runs out of one folder |
| `src/portfolio.rs` | The rules that turn alphas and the book held into the next book |
| `src/rankings.rs` | The universe cut: which names the book may hold, ranked from the features |
| `src/ranked.rs` | How well scores ranked returns each day, and the mean and standard error across days |
| `src/graded.rs` | Daily rank agreement and the mean difference between models on shared days, with its Newey-West standard error |
| `src/better.rs` | A confidence sequence for the mean daily difference between two models |
| `src/choice.rs` | `choose` grades archived scores and cross-validation, then reports whether each candidate beats the current model on shared days in both comparisons and whether the current model ranks clearly worse than chance on archived scores |
| `src/earned.rs` | Returns adjusted for money paid in or taken out, drawdown and turnover. `book` uses it to report what the whole book earned |
| `src/beside.rs` | The book's daily returns regressed on the market's and the yearly spread of their difference |
| `src/session.rs` | The day's inputs to the portfolio: the model's alphas, the cut's eligibility and the stance caps |
| `src/lineup.rs` | From what is known at the end of a day to the names that its book is made of, for recorded and real days alike |
| `model/model.py` | Learning from one table and scoring another. It keeps no model. The only Python here |
| `src/model.rs` | The files that go from one step to the next: a day's features and its scores |
| `src/folds.rs` | Combinatorial purged cross-validation of sessions (López de Prado, *Advances in Financial Machine Learning*, chapters 7 and 12). `Archive::tried` uses the folds to measure how well a recipe ranks days it did not learn from |
| `src/collected.rs` | Reading a day from a local copy of ne-data's store: its publication, listed price history and company figures |
| `src/company.rs` | The company inputs: their names, and what the filings say about each |
| `src/features.rs` | The day's feature table, built from prices and company records exactly as Crucible builds it |
| `src/gaps.rs` | `inputs`: which features, and scores that another recipe learns from, have more gaps on a day in the archive than on the one before it, or are stuck at one value |
| `src/funds.rs` | Counting, from the 13F reports, the funds that raised and cut their holding of each stock |
| `src/solve.rs` | The one call to the optimizer: the best weights inside the limits |
| `src/hard_risk.rs` | The hard-risk rules: loss floor, drawdown ladder and re-entry lockout, from the broker's facts |
| `src/calendar.rs` | NYSE trading days, from a fixed table of holidays |
| `src/risk.rs` | How the names' returns move together (Ledoit-Wolf shrunk covariance) |
| `src/exposure.rs` | `spread`: how the book is spread across stocks and sectors at the end of its newest day |
| `src/settings.rs` | Reading the strategy's settings and cost model; refusing a value that isn't built |
| `src/opening.rs` | From the account before a session and the notes of the last one to what the day's book is made from |
| `src/morning.rs` | From what is known before a session to the orders of the day |
| `src/dry_run.rs` | A whole trading day that is over, from ne-data and the model's scores to the account after it, at the pretended broker |
| `src/quotes.rs` | Which names have a price of now in a file that ne-data's `quotes` keeps writing |
| `src/live.rs` | A whole trading day while it goes on, at the pretended broker and the prices of now, beginning with the account that the engine this replaces had |
| `src/orders.rs` | From weights to whole shares: what to sell and buy, in which order, and when to refuse |
| `src/small_order.rs` | The one small order on a day without any |
| `src/timing.rs` | Whether now is a good moment for an order, and why |
| `src/trading_day.rs` | The orders of a day, minute by minute, and the money that buys may spend |
| `src/broker/mod.rs` | What a trading day needs of a broker, and the key that tells our orders apart |
| `src/broker/clock.rs` | The clock of a trading day that is going on |
| `src/broker/halt.rs` | Whether somebody stopped all orders for today or until the file is gone. A present file must be a valid JSON halt object |
| `src/broker/ib.rs` | An account at Interactive Brokers, read through its gateway |
| `src/broker/journal.rs` | What a day begins with, then each order written down before it goes, and which of them the broker doesn't know. One run at a time |
| `src/broker/ledger.rs` | Whether the day's fills, fees and payments explain the change in cash and holdings. Nothing calls it yet. |
| `src/broker/logged.rs` | A broker that writes each order down first, and counts one that may have gone as open |
| `src/broker/look.rs` | Cash, holdings and orders of one moment, and what the orders take of the money and of the day's limit |
| `src/broker/pretend.rs` | A broker that is only pretended, for tests and for days on which nothing may be sent |
| `src/broker/quoted.rs` | The pretended broker for a day that is going on: at the prices of now, and written down after each change |
| `src/broker/market.rs` | Plays a trading day that is over once more: its clock, and the pretended broker at the prices of each minute |
| `src/broker/protect.rs` | Ending the stops of a holding before it is sold, and keeping one on what is held |
| `src/broker/run.rs` | A whole trading day: which order goes when, and what is there at the end |
| `src/broker/summary.rs` | What each of the day's orders became, and what waiting for a good moment cost or saved |
| `src/learn.rs` | What a model may learn from: which days, stocks and results were known. Scores one day or, under the archive lock, fills missing days after checking existing scores and the recipes they need |
| `src/evening.rs` | Each evening: which days the archive still lacks, and how alike its scores and another engine's rank the stocks |
| `src/book.rs` | The book of the new engine itself: which days it still has to trade, how the newest ended and what the whole book earned |
| `src/why.rs` | What each stock made for the book in a day or in several, and the largest gains and losses |
| `src/recipe.rs` | Reading what a model learns, from what and how often, with the recipes behind it |
| `src/stops.rs` | Which stops at the broker to cancel and to place |
| `src/record.rs` | `record`: the evening's check record for a console, from the lines that `evening`, `book`, `spread` and `inputs` write |
| `src/recorded.rs` | Reading a recorded day of Crucible and the account it had before a session, sharing the Parquet price-row mapping, and comparing a book built here with its recorded one |
