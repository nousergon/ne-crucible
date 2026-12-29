"""Learns from one table and scores another. It sees nothing else: no store, no account, no day.

    model.py RECIPE LEARN ASK SCORES

`RECIPE` is `{"kind": ..., "params": {...}, "columns": [...]}`. `LEARN` and `ASK` are Parquet with those columns, and
`LEARN` also has a `label`. `SCORES` is Parquet with a `score` for each row of `ASK`, in its order, and with a `spread`,
the standard deviation of its error, where the model knows one. It is never written over another file.

A model is never kept. The same recipe and table always make the same one, in seconds, so the table is what to keep.
"""

import io
import json
import math
import os
import sys
import uuid
from pathlib import Path
from typing import Any


class Fault(Exception):
    """Something that ends the program. Its text holds no value from a file."""


def told(_: type[BaseException], fault: BaseException, __: object) -> None:
    """Say why the program ends, in its own words. A library's can quote what it was given, and Python's have paths."""
    print(fault if isinstance(fault, Fault) else f"the model failed: {type(fault).__name__}", file=words, flush=True)
    # Not 1, with which Python itself ends. So whoever sees 3 knows that these are this program's own words.
    os._exit(3)


# Before any library is loaded, because that can fail too. LightGBM itself writes what it was given to both outputs,
# past Python, so nothing goes there any more.
if __name__ == "__main__":
    words = os.fdopen(os.dup(2), "w")
    sys.excepthook = told
    for output in [1, 2]:
        os.dup2(os.open(os.devnull, os.O_WRONLY), output)

import lightgbm  # noqa: E402
import numpy as np  # noqa: E402
import pyarrow as pa  # noqa: E402
import pyarrow.parquet as pq  # noqa: E402
from sklearn.linear_model import BayesianRidge, LinearRegression, Ridge  # noqa: E402

LABEL = "label"
# What a recipe may set, and as what. LightGBM passes over a name that it doesn't know, takes `null` for "not set" and
# reads more settings out of a text, and then the recipe is of another model.
SETTINGS: dict[str, dict[str, Any]] = {
    "ols": {},
    "ridge": {"alpha": float},
    "bayesian_ridge": {
        "max_iter": int,
        "tol": float,
        "alpha_1": float,
        "alpha_2": float,
        "lambda_1": float,
        "lambda_2": float,
    },
    "lightgbm": {
        "num_boost_round": int,
        "seed": int,
        "objective": {"regression", "regression_l1", "huber"},
        "num_leaves": int,
        "max_depth": int,
        "min_child_samples": int,
        "learning_rate": float,
        "feature_fraction": float,
        "bagging_fraction": float,
        "bagging_freq": int,
        "lambda_l1": float,
        "lambda_l2": float,
        "min_split_gain": float,
        "max_bin": int,
    },
}
NEEDED = {"lightgbm": {"num_boost_round", "seed"}}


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
    found = np.column_stack([column.to_numpy() for column in table.columns]).astype("float64")
    # Whoever makes the table leaves out the rows with a gap, and counts them.
    if not found.size or not np.isfinite(found).all():
        raise Fault("the table has no rows, or one with a gap")
    return found


def allowed(value: Any, kind: Any) -> bool:
    if isinstance(kind, set):
        return isinstance(value, str) and value in kind
    # A whole number is also a number, but `true` is none.
    return type(value) is int or (kind is float and type(value) is float and math.isfinite(value))


def read(path: Path) -> tuple[str, dict[str, Any], list[str]]:
    """Read a recipe, and refuse one that a library would take for another."""

    def once(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
        if len(dict(pairs)) != len(pairs):
            raise Fault("the recipe says a thing twice")
        return dict(pairs)

    try:
        recipe = json.loads(path.read_text(), object_pairs_hook=once)
    except (OSError, ValueError) as fault:
        raise Fault(f"the recipe can't be read: {type(fault).__name__}") from None
    if type(recipe) is not dict or set(recipe) != {"kind", "params", "columns"}:
        raise Fault("a recipe is a kind, params and columns")
    kind, params, columns = recipe["kind"], recipe["params"], recipe["columns"]
    if type(kind) is not str or kind not in SETTINGS:
        raise Fault("there is no such kind of model")
    if type(params) is not dict or not (NEEDED.get(kind, set()) <= set(params) <= set(SETTINGS[kind])):
        raise Fault("the recipe lacks a setting, or has one that this kind doesn't know")
    if not all(allowed(value, SETTINGS[kind][name]) for name, value in params.items()):
        raise Fault("a setting has a value that it can't have")
    if type(columns) is not list or not columns or not all(type(column) is str for column in columns):
        raise Fault("a recipe's columns are a list of names")
    return kind, params, columns


def scored(kind: str, params: dict[str, Any], learn: np.ndarray, ask: np.ndarray) -> dict[str, np.ndarray]:
    rows, labels = learn[:, :-1], learn[:, -1]
    if kind == "lightgbm":
        return {"score": np.asarray(trees(params, rows, labels).predict(ask, num_threads=1))}
    if kind == "bayesian_ridge":
        model = BayesianRidge(**params).fit(rows, labels)
        # At its last allowed step it may just have settled. Then one more step changes nothing.
        longer = BayesianRidge(**params | {"max_iter": model.max_iter + 1}).fit(rows, labels)
        if longer.n_iter_ > model.n_iter_:
            raise Fault("the model didn't settle")
        score, spread = model.predict(ask, return_std=True)
        return {"score": score, "spread": spread}
    model = (LinearRegression() if kind == "ols" else Ridge(**params)).fit(rows, labels)
    return {"score": model.predict(ask)}


def trees(params: dict[str, Any], rows: np.ndarray, labels: np.ndarray) -> lightgbm.Booster:
    """Grow the same trees each time: in one thread, and with one number that all choices by chance come from."""
    params = {"objective": "regression", **params}
    rounds, seed = params.pop("num_boost_round"), params["seed"]
    names = ["bagging", "feature_fraction", "data_random", "drop", "extra", "objective"]
    fixed = {"num_threads": 1, "deterministic": True, "force_row_wise": True, "verbosity": -1}
    params |= fixed | {f"{name}_seed": seed for name in names}
    data = lightgbm.Dataset(rows, label=labels, params=params)
    return lightgbm.train(params, data, num_boost_round=rounds)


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
    if len(args) != 4:
        raise Fault("usage: model.py RECIPE LEARN ASK SCORES")
    recipe, learn, ask, out = map(Path, args)
    kind, params, columns = read(recipe)
    scores = scored(kind, params, numbers(learn, [*columns, LABEL]), numbers(ask, columns))
    if not all(np.isfinite(column).all() for column in scores.values()):
        raise Fault("a score is no number")
    pq.write_table(pa.table(scores), made := io.BytesIO())
    save(out, made.getvalue())


if __name__ == "__main__":
    main(sys.argv[1:])
