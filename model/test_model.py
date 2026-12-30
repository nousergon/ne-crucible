import io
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


def table(recipe: str, rows: np.ndarray, asked: np.ndarray) -> bytes:
    """Put what is asked in the middle, because the order of the rows says nothing."""
    first = len(rows) // 2
    labels = [*LABELS[:first], *[None] * len(asked), *LABELS[first : len(rows)]]
    both = np.vstack([rows[:first], asked, rows[first:]])
    of = pa.table({"a": both[:, 0], "label": pa.array(labels, pa.float64()), "b": both[:, 1]})
    pq.write_table(of.replace_schema_metadata({"recipe": recipe}), made := io.BytesIO())
    return made.getvalue()


def run(kind: str, params: dict, *, rows: np.ndarray = ROWS, asked: np.ndarray = ROWS) -> pa.Table:
    recipe = json.dumps({"kind": kind, "params": params})
    return pq.read_table(io.BytesIO(model.main(table(recipe, rows, asked))))


@pytest.mark.parametrize("kind", ["ols", "ridge", "bayesian_ridge"])
def test_a_line_is_not_found_or_columns_are_swapped(kind: str) -> None:
    scores = run(kind, {}, asked=np.array([[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]]))
    assert scores["score"].to_numpy() == pytest.approx([3.5, 2.75, 3.0], abs=0.01)
    assert ("spread" in scores.column_names) == (kind == "bayesian_ridge")


def test_a_model_is_surer_than_it_may_be() -> None:
    far = np.array([[1.0, 1.0], [50.0, -50.0]])
    scores = run("bayesian_ridge", {}, asked=far)
    _, spread = BayesianRidge().fit(ROWS, LABELS).predict(far, return_std=True)
    assert scores["spread"].to_numpy() == pytest.approx(spread, rel=1e-9)
    assert spread[1] > spread[0] * 2


def test_the_same_table_grows_other_trees() -> None:
    first, again, other = (run("lightgbm", TREES | {"seed": seed}) for seed in [3, 3, 4])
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
def test_a_recipe_describes_another_model_than_the_one_that_is_made(kind: str, params: dict) -> None:
    with pytest.raises(model.Fault):
        run(kind, params)


@pytest.mark.parametrize("bad", [np.nan, np.inf])
def test_a_gap_is_learned_from_or_scored(bad: float) -> None:
    gap = ROWS.copy()
    gap[7, 1] = bad
    with pytest.raises(model.Fault, match="gap"):
        run("ols", {}, rows=gap)
    with pytest.raises(model.Fault, match="gap"):
        run("ols", {}, asked=gap)


def test_a_model_that_settled_at_its_last_allowed_step_is_turned_down() -> None:
    steps = BayesianRidge().fit(ROWS, LABELS).n_iter_
    run("bayesian_ridge", {"max_iter": steps})
    with pytest.raises(model.Fault, match="settle"):
        run("bayesian_ridge", {"max_iter": steps - 1})


@pytest.mark.parametrize(
    "recipe",
    [
        '{"kind": "ridge", "params": {"alpha": 1.0, "alpha": 2.0}}',
        '{"kind": "ols", "params": {}, "columns": ["a"]}',
        '{"kind": ["ols"], "params": {}}',
        '{"kind": "ols", "params": []}',
        "[]",
        "{",
    ],
)
def test_a_recipe_that_can_be_read_two_ways_is_read_in_one(recipe: str) -> None:
    with pytest.raises(model.Fault):
        model.read(recipe.encode())


def test_a_table_that_is_not_one_is_learned_from() -> None:
    with pytest.raises(model.Fault, match="no recipe"):
        model.main(b"PAR1")
    of = pa.table({"a": [1.0, 2.0], "label": [1.0, None]})
    for wrong in [
        of.drop(["label"]),
        of.drop(["a"]),
        of.append_column("a", of["a"]),
        of.append_column("b", pa.array(["1", "2"])),
        of.slice(0, 1),
        of.slice(1, 1),
    ]:
        with pytest.raises(model.Fault):
            model.rows(wrong)


def ended(program: str, given: bytes) -> tuple[int, bytes, bytes]:
    done = subprocess.run([sys.executable, program], check=False, capture_output=True, input=given)  # noqa: S603
    return done.returncode, done.stdout, done.stderr


def test_a_library_writes_what_it_was_given_past_the_program() -> None:
    wrong = json.dumps({"kind": "lightgbm", "params": TREES | {"learning_rate": -7.0}})
    given = table(wrong, ROWS, ROWS)
    with pytest.raises(lightgbm.basic.LightGBMError):
        model.main(given)
    assert ended(model.__file__, given) == (3, b"", b"the model failed: LightGBMError\n")
    assert ended(model.__file__, table("[]", ROWS, ROWS)) == (3, b"", b"a recipe is a kind and params\n")
    # Its own scores are alone on the output.
    given = table(json.dumps({"kind": "lightgbm", "params": TREES}), ROWS, ROWS)
    assert ended(model.__file__, given) == (0, model.main(given), b"")


def test_a_library_that_is_not_there_shows_where_the_program_is(tmp_path: Path) -> None:
    (tmp_path / "lightgbm.py").write_text("raise ImportError('a path')")
    shutil.copy(model.__file__, tmp_path / "model.py")
    assert ended(str(tmp_path / "model.py"), b"") == (3, b"", b"the model failed: ImportError\n")
