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
many were not built. `features`, `members`, `session`, `chain` and `write-features` need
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
| `companies STORE DAYS_FOLDER DAY...` | The company figures from ne-data's filings and prices of the trading day before, against the recorded ones. Here the same means that nine of ten recorded values are within 2%, for each figure; the recorded ones lack some filings. `differences` always has the counts, and `companies` how many were built |
| `write-features DAY_FOLDER OUT_FILE` | Writes the features file the Python model reads |
| `account` | Reads the account at Interactive Brokers once and logs how much of it came. It never sends an order |

`ne-crucible --version` names the release. `make check` runs format, lint and tests, as CI does.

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

## Release

Every commit on main that passes CI is a release: CI builds the program as a wheel with `./package.sh`, and
`.github/workflows/release.yml` publishes exactly that as a GitHub release nobody can change, as ne-data does. A
server installs it from the release's lock file; `ne-crucible --version` names it.

## Where each rule is tested

`tests/rules.rs` has one small invented day per rule, named for the failure it prevents. The rule numbers (E10,
E12, ...) are those of the operator's rules list and also appear in the code's comments.

## License

AGPL-3.0-or-later, like Crucible.
