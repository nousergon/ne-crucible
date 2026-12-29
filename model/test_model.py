import json
from pathlib import Path

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq
import pytest
from sklearn.linear_model import BayesianRidge

import model

RNG = np.random.default_rng(1)
ROWS = RNG.normal(1.0, 0.5, (400, 2))
LABELS = ROWS @ [0.5, -0.25] + 3.0 + RNG.normal(0.0, 0.01, 400)
TREES = {"num_boost_round": 5, "seed": 3, "feature_fraction": 0.5, "bagging_fraction": 0.5, "bagging_freq": 1}


def run(folder: Path, kind: str, params: dict, *, rows: np.ndarray = ROWS, asked: np.ndarray = ROWS) -> pa.Table:
    for name in ["recipe", "table", "model", "asked", "scores"]:
        (folder / name).unlink(missing_ok=True)
    (folder / "recipe").write_text(json.dumps({"kind": kind, "params": params, "columns": ["a", "b"]}))
    pq.write_table(pa.table({"a": rows[:, 0], "b": rows[:, 1], "label": LABELS}), folder / "table")
    # Another order, and a column that the model hasn't seen.
    pq.write_table(pa.table({"b": asked[:, 1], "label": asked[:, 0], "a": asked[:, 0]}), folder / "asked")
    model.main(["fit", *(str(folder / name) for name in ["recipe", "table", "model"])])
    model.main(["score", *(str(folder / name) for name in ["model", "asked", "scores"])])
    return pq.read_table(folder / "scores")


@pytest.mark.parametrize("kind", ["ols", "ridge", "bayesian_ridge"])
def test_a_line_is_not_found_or_columns_are_swapped(tmp_path: Path, kind: str) -> None:
    scores = run(tmp_path, kind, {}, asked=np.array([[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]]))
    assert scores["score"].to_numpy() == pytest.approx([3.5, 2.75, 3.0], abs=0.01)
    assert ("spread" in scores.column_names) == (kind == "bayesian_ridge")


def test_a_model_is_surer_than_it_may_be(tmp_path: Path) -> None:
    far = np.array([[1.0, 1.0], [50.0, -50.0]])
    scores = run(tmp_path, "bayesian_ridge", {}, asked=far)
    _, spread = BayesianRidge().fit(ROWS, LABELS).predict(far, return_std=True)
    assert scores["spread"].to_numpy() == pytest.approx(spread, rel=1e-9)
    assert spread[1] > spread[0] * 2


def test_the_same_table_grows_other_trees(tmp_path: Path) -> None:
    first, again, other = (run(tmp_path, "lightgbm", TREES | {"seed": seed}) for seed in [3, 3, 4])
    assert first.equals(again)
    assert not first.equals(other)


@pytest.mark.parametrize(
    ("kind", "params"),
    [
        ("forest", {}),
        ("ols", {"alpha": 1.0}),
        ("lightgbm", {"seed": 3}),
        ("lightgbm", TREES | {"num_leafs": 3}),
        ("lightgbm", TREES | {"objective": "binary"}),
        ("bayesian_ridge", {"max_iter": 1}),
    ],
)
def test_a_recipe_describes_another_model_than_the_one_that_is_made(tmp_path: Path, kind: str, params: dict) -> None:
    with pytest.raises(model.Fault):
        run(tmp_path, kind, params)
    assert not (tmp_path / "model").exists()


@pytest.mark.parametrize("bad", [np.nan, np.inf])
def test_a_gap_is_learned_from_or_scored(tmp_path: Path, bad: float) -> None:
    gap = ROWS.copy()
    gap[7, 1] = bad
    with pytest.raises(model.Fault, match="gap"):
        run(tmp_path, "ols", {}, rows=gap)
    with pytest.raises(model.Fault, match="gap"):
        run(tmp_path, "ols", {}, asked=gap)


def test_a_model_that_decided_something_is_written_over(tmp_path: Path) -> None:
    run(tmp_path, "ols", {})
    before = (tmp_path / "model").read_bytes()
    with pytest.raises(model.Fault, match="FileExistsError"):
        model.main(["fit", *(str(tmp_path / name) for name in ["recipe", "table", "model"])])
    assert (tmp_path / "model").read_bytes() == before
    assert len(list(tmp_path.iterdir())) == 5
