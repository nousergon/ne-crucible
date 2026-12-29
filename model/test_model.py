import json
import shutil
import subprocess
import sys
from pathlib import Path

import lightgbm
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
    for name in ["recipe", "learn", "ask", "scores"]:
        (folder / name).unlink(missing_ok=True)
    (folder / "recipe").write_text(json.dumps({"kind": kind, "params": params, "columns": ["a", "b"]}))
    pq.write_table(pa.table({"a": rows[:, 0], "b": rows[:, 1], "label": LABELS}), folder / "learn")
    # Another order, and a column that is no matter of the model.
    pq.write_table(pa.table({"b": asked[:, 1], "label": asked[:, 0], "a": asked[:, 0]}), folder / "ask")
    model.main(given(folder))
    return pq.read_table(folder / "scores")


def given(folder: Path) -> list[str]:
    return [str(folder / name) for name in ["recipe", "learn", "ask", "scores"]]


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
        ("lightgbm", TREES | {"seed": None}),
        ("lightgbm", TREES | {"num_leaves": "3 max_bin=7"}),
        ("ridge", {"alpha": True}),
        ("bayesian_ridge", {"max_iter": 1}),
    ],
)
def test_a_recipe_describes_another_model_than_the_one_that_is_made(tmp_path: Path, kind: str, params: dict) -> None:
    with pytest.raises(model.Fault):
        run(tmp_path, kind, params)
    assert not (tmp_path / "scores").exists()


@pytest.mark.parametrize("bad", [np.nan, np.inf])
def test_a_gap_is_learned_from_or_scored(tmp_path: Path, bad: float) -> None:
    gap = ROWS.copy()
    gap[7, 1] = bad
    with pytest.raises(model.Fault, match="gap"):
        run(tmp_path, "ols", {}, rows=gap)
    with pytest.raises(model.Fault, match="gap"):
        run(tmp_path, "ols", {}, asked=gap)


def test_scores_that_decided_something_are_written_over(tmp_path: Path) -> None:
    run(tmp_path, "ols", {})
    before = (tmp_path / "scores").read_bytes()
    with pytest.raises(model.Fault, match="FileExistsError"):
        model.main(given(tmp_path))
    assert (tmp_path / "scores").read_bytes() == before
    assert len(list(tmp_path.iterdir())) == 4


def test_a_model_that_settled_at_its_last_allowed_step_is_turned_down(tmp_path: Path) -> None:
    steps = BayesianRidge().fit(ROWS, LABELS).n_iter_
    run(tmp_path, "bayesian_ridge", {"max_iter": steps})
    with pytest.raises(model.Fault, match="settle"):
        run(tmp_path, "bayesian_ridge", {"max_iter": steps - 1})


@pytest.mark.parametrize(
    "recipe",
    [
        '{"kind": "ridge", "params": {"alpha": 1.0, "alpha": 2.0}, "columns": ["a"]}',
        '{"kind": "ols", "params": {}, "columns": "ab"}',
        '{"kind": "ols", "params": {}, "columns": []}',
        '{"kind": ["ols"], "params": {}, "columns": ["a"]}',
        "[]",
    ],
)
def test_a_recipe_that_can_be_read_two_ways_is_read_in_one(tmp_path: Path, recipe: str) -> None:
    (tmp_path / "recipe").write_text(recipe)
    with pytest.raises(model.Fault):
        model.read(tmp_path / "recipe")


def ended(folder: Path, program: str) -> tuple[int, str, str]:
    command = [sys.executable, program, *given(folder)]
    done = subprocess.run(command, check=False, capture_output=True, text=True)  # noqa: S603 - this program itself
    return done.returncode, done.stdout, done.stderr


def test_a_library_writes_what_it_was_given_past_the_program(tmp_path: Path) -> None:
    with pytest.raises(lightgbm.basic.LightGBMError):
        run(tmp_path, "lightgbm", TREES | {"learning_rate": -7.0})
    assert ended(tmp_path, model.__file__) == (1, "", "the model failed: LightGBMError\n")
    (tmp_path / "recipe").write_text("[]")
    assert ended(tmp_path, model.__file__) == (1, "", "a recipe is a kind, params and columns\n")


def test_a_library_that_is_not_there_shows_where_the_program_is(tmp_path: Path) -> None:
    (tmp_path / "lightgbm.py").write_text("raise ImportError('a path')")
    shutil.copy(model.__file__, tmp_path / "model.py")
    assert ended(tmp_path, str(tmp_path / "model.py")) == (1, "", "the model failed: ImportError\n")
