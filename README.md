# ne-crucible

Builds the day's stock portfolio from plain files: the book held, a model's alphas, and the strategy's settings. It
is the Rust rebuild of the calculating part of [Crucible](https://github.com/nousergon/crucible), checked against the
books Crucible made.

## Status

Builds every calculating step of a day: features from prices and company records, the universe cut, the session's
alphas and eligibility, and the book. Each step is compared with the record of the day Crucible made. Nothing here
sends an order.

## Use

Needs [rustup](https://rustup.rs) and `make`. The first `cargo` command installs the Rust version named in
`rust-toolchain.toml`. Build with `NE_CRUCIBLE_SHA=$(git rev-parse HEAD) cargo build --release` so every log line
names the commit that wrote it. Each comparing step takes `DAYS_FOLDER DAY...`, prints one JSON line per day and a last
line, done or failed, and exits 0 if every day is the same, 1 if at least one day differs and every day was built,
or 2 if at least one day was not built or for a usage error. The failed line says how many days differ and how
many were not built. `features`, `members`, `session`, `chain`, `write-features`, `dry-run` and `live` need
`NE_CRUCIBLE_LIQUIDITY_FLOOR_USD`, the dollar volume a liquid name must trade in a day.
`account` needs `NE_CRUCIBLE_GATEWAY` (host and port of IB Gateway), `NE_CRUCIBLE_GATEWAY_CLIENT` (a number
that no other program there has) and `NE_CRUCIBLE_ACCOUNT`.

Every result line has `step`, `day` (the day folder's last component), `same` (boolean), `differences` (empty when
the day is the same) and `ms`. `compare` and `chain` also have `orders`, `shares_off`, `weight_off` and `fallback`.
`features` adds `features` and `inputs`, `members` adds `members` and `recorded`, and `session` adds `names` and
`stances`.

| Step | What it builds and compares |
| --- | --- |
| `features` | The day's feature table from its prices, against the recorded features |
| `members` | The universe cut from the features, against the recorded members, in order |
| `session` | The session's alphas, eligibility and stance caps, against the recorded session inputs |
| `compare` | The book from the recorded session inputs, against the recorded book |
| `chain` | The book from prices through every step above, against the recorded book |
| `hard-risk` | The day's forced exits, lockouts and drawdown rung from the broker's facts and the session before, against the recorded decision |
| `write-features DAY_FOLDER OUT_FILE` | Writes the features file the Python model reads |
| `write-features STORE DAY OUT_FILE` | The same for the stocks that are in an index on the day, from a copy of ne-data's store and nothing else |
| `dry-run STORE DAY SCORES SETTINGS OUT_FILE [LAST_FILE]` | Trades a day that is over at a pretended broker, from what was known before it. See below |
| `live STORE DAY SCORES SETTINGS DAY_FOLDER` | Trades `DAY` while it goes on, by the real clock and the prices of now, at a pretended broker. [A day that is going on](#a-day-that-is-going-on) |
| `calendar DAY` | Logs a line `calendar`: whether the market has a session on `DAY` (`trades`) |
| `score ARCHIVE RECIPES NAME [DAY]` | Scores a day's stocks. Without `DAY`, fills missing scores by `NAME`, oldest first, without replacing existing scores. Score the recipes it learns from first. A missing input day stops the run before it writes anything. A formula starts when features and all its input scores are available. A learned recipe starts later by the sum of its minimum training days, label horizon and refit cadence, all in trading days. [Scores](#scores) says how |
| `choose ARCHIVE RECIPES NAME OTHER...` | For the monthly choice, compares each `OTHER` with the current `NAME` on archived scores (`lived`) and cross-validation (`tried`). It reports `better` as 1 only for a lead in both and `faded` as 1 when `NAME` ranks clearly worse than chance on `lived`. It changes neither the archive nor the recipe in use |
| `evening STORE ARCHIVE RECIPES NAME OTHER_SCORES` | Makes the features and scores of each published day that isn't scored by `NAME` in the archive, the oldest first. It goes on from the first day that `score` has scored by `NAME`: what is before that is the past, and must be there. Then it logs a line `in the archive` for each of the newest ten days: how many stocks, how alike another engine's `OTHER_SCORES/DAY.json` rank them (`alike`, `stocks_in_both`), and of a day that it made `rows_learned` and `ms`. Run again after a failure, it goes on where it stopped |
| `inputs ARCHIVE RECIPES NAME` | Says which inputs of `NAME` and of the recipes that it learns from, features and scores, broke. It reads the archive alone, so it says so also after an evening that failed. Each of the newest ten days is compared with the latest day before it in the archive, `since`: a warning names each input that lacks a value for over 2% more of the stocks, or that has one value for all stocks and hadn't. A line `the inputs of a day` counts them (`more_gaps`, `stuck`) and all `inputs`. A day that can't be compared, or that the archive begins with, is an error of its own: the others are said, then the run fails |
| `book STORE ARCHIVE RECIPES NAME SETTINGS` | After `evening`, trades each day that is scored and later than the book, in a `dry-run` that goes on from the day before. The book is in `ARCHIVE/book/` and begins with cash alone on the newest day. Then it logs a line `in the book` for each of its newest ten days: worth, holdings, orders, and `look`, which is 1 if somebody should look at the day. With at least three closes, it follows them with `the book so far`: the number of days, total and yearly return, yearly spread, Sharpe ratio when defined, deepest fall and yearly turnover for the whole book. Then `beside the market` compares its daily returns with those of the recipe's `benchmark`, dividends included: `days` that have both, the market's total over them, beta, alpha (`alpha_error` is its standard error for a day), correlation, and the yearly spread of the difference. What isn't known is null. At last it names the stocks that gained and lost the most, five of each, in dollars, dividends included: once `since` the first day of the book, once for the newest day alone, each with a line for all others |
| `spread STORE ARCHIVE` | Says how the book in `ARCHIVE/book/` is spread at the end of its newest day: a line `how the book is spread` with the invested part, the largest holding, and how many equal holdings would spread it as much (`effective`, null for cash alone), and a line `in a sector` with each sector's part. The parts are of the book's worth, and `unknown` is the sector of a stock that no index names one for |
| `record LINES OUT_FILE` | Writes the evening's check record for a console to `OUT_FILE`, from the JSON lines that `evening`, `book`, `spread` and `inputs` wrote to `LINES`: a row for each day in the archive, with the book's and the inputs' figures of that day and the evening's figures on the book's newest day, a row for each stock that made or lost the most and each sector, and a finding for each input that broke on one of the newest days. A figure that no line said is missing, and the summary says `not known` |
| `account` | Reads the account at Interactive Brokers once and logs how much of it came. It never sends an order |

`ne-crucible --version` names the release. `make check` runs format, lint and tests, as CI does.

## Model

`model/model.py` learns from some rows of a table and scores the others. It is the only part in Python, because the
libraries are there. It sees nothing else, so it can't learn from a day that it is tested on: whoever makes the table
never gives it that day's result.

```sh
cd model
uv run --locked model.py < TABLE > SCORES
```

The table is Parquet: one row for each stock and day, the columns to learn from, and `label`, which is what to learn. A
row without a label is one to score. Its metadata has the `recipe` as JSON, such as
`{"kind": "ridge", "params": {"alpha": 1.0}}`. The kinds are `ols`, `ridge`, `bayesian_ridge` and `lightgbm`, with the
settings of scikit-learn and LightGBM. A setting that a kind doesn't know is a fault. So is a row with a gap: leave such
rows out. `SCORES` has one `score` for each row without a label, in their order. For `bayesian_ridge` it also has a
`spread`, the standard deviation of the score's error.

The program reads and writes no file, and it keeps no model: the same table always gives the same scores on the same
machine, in seconds. When something is wrong it ends with 3 and says why in one line, which never holds a value from the
table. `make check-model` checks this part and needs [uv](https://docs.astral.sh/uv/).

## Scores

Each evening, after `write-features`, this scores the day's stocks:

```sh
(cd model && uv sync --locked)
NE_CRUCIBLE_PYTHON=model/.venv/bin/python cargo run --release -- score ARCHIVE RECIPES NAME 2026-01-02
```

A release is installed with these libraries, and there `ne-crucible score ARCHIVE RECIPES NAME 2026-01-02` is enough.

`RECIPES` holds one YAML file for each recipe, `NAME.yaml`: its columns, what it should foresee, which model it is, and
how often it learns anew. A recipe can learn from other recipes' scores, which are then made first. `src/learn.rs` says
what is in the folder `ARCHIVE`. To begin with, put a table of features for each past day in it. For a recipe that learns
from others also put their past scores there. Score one day first: its file shows what each file says as `recipe`.

- **A model never sees what wasn't known.** It learns from a day only once that day's result is there.
- **A result is what a holder earned** as a share of the price: the sum of the daily logarithmic moves, with splits and
  dividends taken out, turned into a simple return. The ratio of two prices would show a split as a loss.
- **Gaps are counted, not filled.** If more rows are missing than the recipe allows, nothing is scored.
- **No trading day may be missing** between the first file of a kind and the day that is scored, or the scores would change
  once somebody adds it.
- **For each day the recipes share one read of the features** in the columns they use. A file that is broken, of another
  day or from another recipe is a fault and not a gap, and so is one that comes or goes meanwhile.
- **Nothing is kept but the scores.** The same archive always gives the same ones, so a second run with `DAY` checks the
  first. A run that is killed while it writes can leave a `.partial-` file, which nothing reads.
- **One run at a time** has the archive. A second one ends at once and says so.

A recorded day is a folder of Crucible's files for one day: `input_panel.parquet`, `input_features.parquet`,
`input_coverage.json` (the names that left the universe), `input_universe_members.json`, `input_u_arm.yaml`,
`input_predictions.json`, `input_session_inputs.json`, `input_hard_risk.json`, `input_s_params.yaml`,
`input_s_arm.yaml`, `result_order_book.json` and, for the hard-risk step, `input_previous_hard_risk.json` (the
newest decision before the day; none on the first session). Recorded days hold positions and signals, so they live with the
operator, never here.

The features step reads the company inputs, and the institutional accumulation, from the recorded features file,
because the records keep no fund counts. Those columns are inputs there and are not compared; the fund-count rule
is checked by a unit test instead.

A book passes when every order is within one share of the recorded one, the same names trade, and every alpha rank
is the same.

## Dry run

`dry-run` trades a day that is over with a book of its own. It takes a copy of ne-data's `STORE` that has published both
the `DAY` and the session before, and the model's `SCORES` for the session before. Nothing is sent anywhere. The way of
the prices within the day is made up from the day's high, low and close, so a dry run shows that everything works
together, and not what a day would have earned.

`SETTINGS` is a folder with the operator's settings: `s_params.yaml`, `s_arm.yaml` and `u_arm.yaml` as in a recorded day, and
`dry_run.yaml`:

```yaml
cash: 1000000.0         # of the first day
money: 1000000.0        # the most that the book uses
max_order: 100000.0
max_session: 500000.0
gap: 0.2                # a name that fell by this share over night is sold whole
least_small: 1000.0     # the one order of a quiet day is worth at least this much
cash_kept: 0.0          # no buy touches it
stop_below: 0.1         # how far under the price a stop is
moments:                # when an order goes; the times are seconds since midnight in New York
  {near_price_from: 50400, all_from: 54000, from_high: 0.03, above_support: 0.02, from_low: 0.03, near_price: 0.015}
```

What splits over night counts in new shares in the morning, as at a real broker. ne-data's `splits.json` says so before the
day. If that list is older than five days, no name is sold because it fell. ne-data keeps only the newest list, so a dry run
of an older day also knows what was corrected since then.

A dividend is paid in cash before the session from which a buyer no longer gets it, though a real one comes weeks later. For a
spin-off the holder gets its worth in cash instead of the other company's shares. `paid_out` in `OUT_FILE` has the sum of both for each stock, with
what is left of a share after a split.

How the day ended is in `OUT_FILE`: the account with the cost and the stop of each holding, the notes for the next session,
each order, and what somebody must look at. The log repeats that with `look at this day`.
The next session takes that file as its `LAST_FILE`, and no other day does. Without one the book begins with cash alone.
The stops go on over night. What they sell at the next open is gone before that day's orders are planned. If a name that is held or wanted has no price on the
day, nothing is bought or sold for the book, and the stops stay as they were. A day without an `OUT_FILE` can be run again,
and one that is there is never replaced.

## A day that is going on

`live` trades `DAY` from the open to the close by the real clock, with everything that a real day has but the broker, which is
pretended and fills each order at the newest price. Nothing is sent. `STORE`, `SCORES` and `SETTINGS` are as in a dry run, before
the day is published. `cash` in `dry_run.yaml` isn't used.

The day begins with the account that the engine this replaces had that morning, so the two can be compared day by day.
`DAY_FOLDER` is for this day alone:

| File | What it is |
|---|---|
| `order_book.json`, `hard_risk.json`, `previous_hard_risk.json` | Given: that engine's records of the morning, and its hard-risk decision of the session before |
| `names.json` | Written once: the names whose prices the day needs |
| `quotes.json` | Given and renewed about every minute: their prices, as ne-data's `quotes --names names.json` prints them. Replace the file whole. Prices of another day, `suspect` ones, and a file that is five minutes old don't count |
| `halt.json` | Given to stop all orders: `{"mode": "freeze"}`, or `{"mode": "hold", "day": "2026-03-06"}` for one day. The stops go on |
| `journal/`, `broker.json` | The plan, each order before it goes, and the pretended account |
| `end.json` | Written after the close: the account, each order, and what was not sent |

A day that broke off is over. What it had seen of the prices is gone, so `live` refuses a folder in which a day was begun, and
the files say how far it came. If a name that the book wants or holds has no price within five minutes of the open, or of a
later start of `live`, what it calculates before included, there are no orders for the book on the day, only stops. An order
whose name has no price at its moment waits for the next one. What is held and has no price at the close is named in `end.json`.
The morning takes far more memory than the day, so `live` starts it as a program of its own, `live-morning`, which is of no use
alone.

## Release

Every commit on main that passes CI is a release: CI builds the program as a wheel with `./package.sh`, and
`.github/workflows/release.yml` publishes exactly that as a GitHub release nobody can change, as ne-data does. A
server installs it from the release's lock file; `ne-crucible --version` names it.

## Where each rule is tested

`tests/rules.rs` has one small invented day per rule, named for the failure it prevents. The rule numbers (E10,
E12, ...) are those of the operator's rules list and also appear in the code's comments.

## License

AGPL-3.0-or-later, like Crucible.
