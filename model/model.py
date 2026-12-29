"""Fits a model on the table it is given, and asks one for scores. It sees nothing else: no store, no account, no day.

    model.py fit RECIPE TABLE MODEL
    model.py score MODEL TABLE SCORES

`RECIPE` is `{"kind": ..., "params": {...}, "columns": [...]}`. The tables are Parquet with those columns, and for `fit`
with a `label`. `SCORES` is Parquet with a `score` for each row of the table, in its order, and with a `spread`, the
standard deviation of its error, where the model knows one. No file is ever written over.
"""

import io
import json
import math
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
LINES = {"ols": LinearRegression, "ridge": Ridge, "bayesian_ridge": BayesianRidge}
# What the library's own `predict` works with, and its shape: one number for each letter `n` and column.
LEARNED = {"coef_": "n", "intercept_": ""}
UNSURE = {"alpha_": "", "sigma_": "nn", "X_offset_": "n"}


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


def allowed(value: Any, kind: Any) -> bool:
    if isinstance(kind, set):
        return isinstance(value, str) and value in kind
    # A whole number is also a number, but `true` is none.
    return type(value) is int or (kind is float and type(value) is float and math.isfinite(value))


def fit(recipe: dict[str, Any], table: Path) -> dict[str, Any]:
    if set(recipe) != {"kind", "params", "columns"}:
        raise Fault("a recipe is a kind, params and columns")
    kind, params, columns = recipe["kind"], recipe["params"], recipe["columns"]
    if kind not in SETTINGS:
        raise Fault("there is no such kind of model")
    if not (NEEDED.get(kind, set()) <= set(params) <= set(SETTINGS[kind])):
        raise Fault("the recipe lacks a setting, or has one that this kind doesn't know")
    if not all(allowed(value, SETTINGS[kind][name]) for name, value in params.items()):
        raise Fault("a setting has a value that it can't have")
    read = numbers(table, [*columns, LABEL])
    rows, labels = read[:, :-1], read[:, -1]
    if kind == "lightgbm":
        return {"kind": kind, "columns": columns, "learned": trees(params, rows, labels)}
    model = LINES[kind](**params).fit(rows, labels)
    # At its last allowed step it may just have settled. Then one more step changes nothing.
    if kind == "bayesian_ridge" and model.n_iter_ == model.max_iter:
        longer = BayesianRidge(**params | {"max_iter": model.max_iter + 1}).fit(rows, labels)
        if longer.n_iter_ > model.n_iter_:
            raise Fault("the model didn't settle")
    learned = {name: np.asarray(getattr(model, name)).tolist() for name in shapes(kind)}
    return {"kind": kind, "columns": columns, "learned": learned}


def shapes(kind: str) -> dict[str, str]:
    return LEARNED | UNSURE if kind == "bayesian_ridge" else LEARNED


def trees(params: dict[str, Any], rows: np.ndarray, labels: np.ndarray) -> str:
    """Grow the same trees each time: in one thread, and with one number that all choices by chance come from."""
    params = {"objective": "regression", **params}
    rounds, seed = params.pop("num_boost_round"), params["seed"]
    names = ["bagging", "feature_fraction", "data_random", "drop", "extra", "objective"]
    fixed = {"num_threads": 1, "deterministic": True, "force_row_wise": True, "verbosity": -1}
    params |= fixed | {f"{name}_seed": seed for name in names}
    data = lightgbm.Dataset(rows, label=labels, params=params)
    return lightgbm.train(params, data, num_boost_round=rounds).model_to_string()


def score(model: dict[str, Any], table: Path) -> pa.Table:
    if set(model) != {"kind", "columns", "learned"} or model["kind"] not in SETTINGS:
        raise Fault("this is no model")
    kind, columns, learned = model["kind"], model["columns"], model["learned"]
    rows = numbers(table, columns)
    if kind == "lightgbm":
        return pa.table({"score": np.asarray(lightgbm.Booster(model_str=learned).predict(rows, num_threads=1))})
    if set(learned) != set(shapes(kind)):
        raise Fault("the model lacks something that it learned")
    made = LINES[kind]()
    for name, shape in shapes(kind).items():
        value = np.array(learned[name], dtype="float64")
        if value.shape != (len(columns),) * len(shape):
            raise Fault("what the model learned doesn't fit its columns")
        setattr(made, name, value)
    if kind == "bayesian_ridge":
        found, spread = made.predict(rows, return_std=True)
        return pa.table({"score": found, "spread": spread})
    return pa.table({"score": made.predict(rows)})


def once(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    if len(dict(pairs)) != len(pairs):
        raise Fault("the recipe or the model says a thing twice")
    return dict(pairs)


def described(path: Path) -> dict[str, Any]:
    try:
        return json.loads(path.read_text(), object_pairs_hook=once)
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
    # LightGBM itself writes what it was given to both outputs, past Python. Only this program's own words get out.
    words = os.fdopen(os.dup(2), "w")
    for output in [1, 2]:
        os.dup2(os.open(os.devnull, os.O_WRONLY), output)
    try:
        main(sys.argv[1:])
    except Fault as fault:
        print(fault, file=words, flush=True)
        sys.exit(1)
    except Exception as fault:  # noqa: BLE001 - a library's own words can quote what it was given
        print(f"the model failed: {type(fault).__name__}", file=words, flush=True)
        sys.exit(1)
