#!/usr/bin/env python3
"""Validate Draft-PR fast path and archive-backed sharding invariants in .github/workflows/ci.yml."""

import pathlib
import sys
import yaml

CI_YML = pathlib.Path(__file__).resolve().parent.parent / ".github" / "workflows" / "ci.yml"


def main() -> int:
    data = yaml.safe_load(CI_YML.read_text(encoding="utf-8"))
    on_block = data.get("on") or data.get(True)
    pr_types = on_block["pull_request"]["types"]
    for required in ("opened", "synchronize", "reopened", "ready_for_review", "labeled"):
        assert required in pr_types, f"missing pull_request.types entry: {required}"

    conc_group = data["concurrency"]["group"]
    assert "draft" in conc_group and "ready" in conc_group, "concurrency group must separate draft and ready runs"
    assert "full-ci" in conc_group, "concurrency group must honour full-ci label"

    gate_with = data["jobs"]["gate"]["with"]
    shards_expr = str(gate_with["test-shards"])
    archive_expr = str(gate_with["archive-command"])
    after_expr = str(gate_with["after-archive-command"])
    cmd_expr = str(gate_with["command"])

    assert "github.event.pull_request.draft" in shards_expr, "test-shards must gate on draft status"
    assert "&& 0 ||" not in shards_expr.replace("\n", " "), "must not use falsy '&& 0 ||' in GHA expression"
    assert "cargo xtask ci --archive" in archive_expr, "archive-command must invoke cargo xtask ci --archive"
    assert "cargo xtask ci --after-archive" in after_expr, "after-archive-command must invoke cargo xtask ci --after-archive"
    assert "Draft PR fast path" in cmd_expr, "command must provide explicit draft fast-path message"
    assert "|| ''" in archive_expr and "|| ''" in after_expr, "archive/after-archive commands must evaluate to empty string when unsharded"

    print("ci.yml draft fast-path and archive-sharding checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
