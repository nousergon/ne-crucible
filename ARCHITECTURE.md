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
| `src/features.rs` | The day's feature table, built from prices and company records exactly as Crucible builds it |
| `src/solve.rs` | The one call to the optimizer: the best weights inside the limits |
| `src/risk.rs` | How the names' returns move together (Ledoit-Wolf shrunk covariance) |
| `src/settings.rs` | Reading the strategy's settings and cost model; refusing a value that isn't built |
| `src/recorded.rs` | Reading a recorded day of Crucible, and comparing a book built here with its recorded one |
