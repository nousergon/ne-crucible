"""Fits a model on the table it is given, and asks one for scores. It sees nothing else: no store, no account, no day.

    model.py fit RECIPE TABLE MODEL
    model.py score MODEL TABLE SCORES

`RECIPE` is `{"kind": ..., "params": {...}, "columns": [...]}`. The tables are Parquet with those columns, and for `fit`
with a `label`. `SCORES` is Parquet with a `score` for each row of the table, in its order, and with a `spread`, the
standard deviation of its error, where the model knows one. No file is ever written over.
"""

import io
import json
import os
import sys
import uuid
from pathlib import Path
from typing import Any

import lightgbm
import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq
from sklearn.linear_model import BayesianRidge, LinearRegression, Ridge

LABEL = "label"
# What a recipe may set. LightGBM passes over a name that it doesn't know, and then the recipe is of another model.
SETTINGS = {
    "ols": set(),
    "ridge": {"alpha"},
    "bayesian_ridge": {"max_iter", "tol", "alpha_1", "alpha_2", "lambda_1", "lambda_2"},
    "lightgbm": {
        "num_boost_round",
        "seed",
        "objective",
        "num_leaves",
        "max_depth",
        "min_child_samples",
        "learning_rate",
        "feature_fraction",
        "bagging_fraction",
        "bagging_freq",
        "lambda_l1",
        "lambda_l2",
        "min_split_gain",
        "max_bin",
    },
}
NEEDED = {"lightgbm": {"num_boost_round", "seed"}}
OBJECTIVES = {"regression", "regression_l1", "huber"}


class Fault(Exception):
    """Something that ends the program. Its text holds no value from a file."""


def numbers(path: Path, columns: list[str]) -> np.ndarray:
    """Read these columns, one row for each stock and day."""
    if len(set(columns)) != len(columns):
        raise Fault("a column is there twice")
    try:
        table = pq.read_table(path, columns=columns)
    except (OSError, pa.ArrowException) as fault:
        raise Fault(f"the table can't be read: {type(fault).__name__}") from None
    if table.column_names != columns:
        raise Fault("the table lacks a column, or has one twice")
    if not all(pa.types.is_floating(field.type) for field in table.schema):
        raise Fault("a column has no numbers")
    read = np.column_stack([column.to_numpy() for column in table.columns]).astype("float64")
    # Whoever makes the table leaves out the rows with a gap, and counts them.
    if not read.size or not np.isfinite(read).all():
        raise Fault("the table has no rows, or one with a gap")
    return read


def fit(recipe: dict[str, Any], table: Path) -> dict[str, Any]:
    if set(recipe) != {"kind", "params", "columns"}:
        raise Fault("a recipe is a kind, params and columns")
    kind, params, columns = recipe["kind"], recipe["params"], recipe["columns"]
    if kind not in SETTINGS:
        raise Fault("there is no such kind of model")
    if not (NEEDED.get(kind, set()) <= set(params) <= SETTINGS[kind]):
        raise Fault("the recipe lacks a setting, or has one that this kind doesn't know")
    read = numbers(table, [*columns, LABEL])
    rows, labels = read[:, :-1], read[:, -1]
    made = {"kind": kind, "columns": columns}
    if kind == "lightgbm":
        return made | {"trees": trees(params, rows, labels)}
    if kind == "bayesian_ridge":
        model = BayesianRidge(**params).fit(rows, labels)
        if model.n_iter_ >= model.max_iter:
            raise Fault("the model didn't settle")
        # What `BayesianRidge.predict(return_std=True)` works with.
        spread = {"noise": 1.0 / model.alpha_, "weights": model.sigma_.tolist(), "center": model.X_offset_.tolist()}
        made["spread"] = spread
    else:
        model = (LinearRegression() if kind == "ols" else Ridge(**params)).fit(rows, labels)
    return made | {"weights": model.coef_.tolist(), "start": float(model.intercept_)}


def trees(params: dict[str, Any], rows: np.ndarray, labels: np.ndarray) -> str:
    """Grow the same trees each time: in one thread, and with one number that all choices by chance come from."""
    if params.get("objective", "regression") not in OBJECTIVES:
        raise Fault("the objective isn't one that this slot compares")
    params = {"objective": "regression", **params}
    rounds, seed = params.pop("num_boost_round"), params["seed"]
    names = ["bagging", "feature_fraction", "data_random", "drop", "extra", "objective"]
    fixed = {"num_threads": 1, "deterministic": True, "force_row_wise": True, "verbosity": -1}
    params |= fixed | {f"{name}_seed": seed for name in names}
    data = lightgbm.Dataset(rows, label=labels, params=params)
    return lightgbm.train(params, data, num_boost_round=rounds).model_to_string()


def score(model: dict[str, Any], table: Path) -> pa.Table:
    rows = numbers(table, model["columns"])
    if model["kind"] == "lightgbm":
        found = lightgbm.Booster(model_str=model["trees"]).predict(rows, num_threads=1)
        return pa.table({"score": np.asarray(found)})
    scores = {"score": rows @ np.array(model["weights"]) + model["start"]}
    if spread := model.get("spread"):
        off = rows - np.array(spread["center"])
        unsure = ((off @ np.array(spread["weights"])) * off).sum(axis=1)
        scores["spread"] = np.sqrt(unsure.clip(0.0) + spread["noise"])
    return pa.table(scores)


def described(path: Path) -> dict[str, Any]:
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError) as fault:
        raise Fault(f"the recipe or the model can't be read: {type(fault).__name__}") from None


def save(out: Path, made: bytes) -> None:
    """Write all of it or nothing, and never over another file: a link isn't made where one is."""
    draft = out.with_name(f"{out.name}.{uuid.uuid4()}")
    try:
        draft.write_bytes(made)
        os.link(draft, out)
    except OSError as fault:
        raise Fault(f"the output can't be written: {type(fault).__name__}") from None
    finally:
        draft.unlink(missing_ok=True)


def main(args: list[str]) -> None:
    match args:
        case ["fit", recipe, table, out]:
            model = json.dumps(fit(described(Path(recipe)), Path(table)), allow_nan=False)
            save(Path(out), model.encode())
        case ["score", model, table, out]:
            scores = score(described(Path(model)), Path(table))
            if not all(np.isfinite(column.to_numpy()).all() for column in scores.columns):
                raise Fault("a score is no number")
            pq.write_table(scores, made := io.BytesIO())
            save(Path(out), made.getvalue())
        case _:
            raise Fault("usage: model.py fit RECIPE TABLE MODEL | model.py score MODEL TABLE SCORES")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except Fault as fault:
        sys.exit(str(fault))
    except Exception as fault:  # noqa: BLE001 - a library's own words can quote what it was given
        sys.exit(f"the model failed: {type(fault).__name__}")
