.PHONY: check check-model fix

check:
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked --quiet

check-model:
	cd model && uv run --locked ruff format --check . && uv run --locked ruff check . && uv run --locked pytest --quiet
	cargo test --locked --quiet --lib learn -- --ignored

fix:
	cargo fmt
	cargo clippy --fix --all-targets --allow-dirty
