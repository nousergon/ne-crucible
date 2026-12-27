# ne-crucible

Builds the day's stock portfolio from plain files: the book held, a model's alphas, and the strategy's settings. It
is the Rust rebuild of the calculating part of [Crucible](https://github.com/nousergon/crucible), checked against the
books Crucible made.

## Status

The portfolio step only. Features, rankings and a daily read-only run come next. Nothing here sends an order.

## Use

Needs [rustup](https://rustup.rs) and `make`. The first `cargo` command installs the Rust version named in
`rust-toolchain.toml`.

| Command | What it does |
| --- | --- |
| `cargo run --release -- compare DAYS_FOLDER DAY...` | Build each recorded day again and compare it with the recorded book. One JSON line per day; exit 1 if one differs |
| `NE_CRUCIBLE_LIQUIDITY_FLOOR_USD=N cargo run --release -- features DAYS_FOLDER DAY...` | Build each recorded day's features from its prices and compare every computed column with the recorded one |
| `make check` | Format, lint and tests. CI runs the same command |

A recorded day is a folder of Crucible's files for one day: `input_session_inputs.json`, `input_hard_risk.json`,
`input_s_params.yaml`, `input_s_arm.yaml`, `input_panel.parquet`, `input_features.parquet`, `input_coverage.json`
(the names that left the universe) and `result_order_book.json`. Recorded days hold positions and signals, so they live with the operator, never here.

The features replay reads the company inputs, and the institutional accumulation, from the recorded features file,
because the records keep no fund counts. Those columns are inputs there and are not compared; the fund-count rule
is checked by a unit test instead.

A day passes when every order is within one share of the recorded one, the same names trade, and every alpha rank is
the same.

## Release

Every commit on main that passes CI is a release: CI builds the program as a wheel with `./package.sh`, and
`.github/workflows/release.yml` publishes exactly that as a GitHub release nobody can change, as ne-data does. A
server installs it from the release's lock file; `ne-crucible --version` names it.

## Where each rule is tested

`tests/rules.rs` has one small invented day per rule, named for the failure it prevents. The rule numbers (E10,
E12, ...) are those of the operator's rules list and also appear in the code's comments.

## License

AGPL-3.0-or-later, like Crucible.
