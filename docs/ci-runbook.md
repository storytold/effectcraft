# CI runbook

How a change lands on `main`, what to do when that path is stuck, and how to undo a bad landing.
What each CI job runs is in [testing.md](testing.md).

## The check to read

`ci / required` (in `.github/workflows/ci.yml`) is green only when every leg of the gate passed, or
skipped on purpose (a Markdown-only change skips the test legs). A failed or cancelled leg reads red.
When the whole run or the gate call is cancelled (a newer push superseded it, on a PR or through main's
`main CI turn`) or skipped, `ci / required` does not run, so the run ends `cancelled`, not red. No ruleset
requires it, so it is the check people and AutoCraft read, not a lock.

- Drafts run the same gate. A cancelled run leaves no `ci / required` result: re-run it, or push.
  Marking a PR ready for review runs the gate again.
- Adding or removing the `full-ci`, `test-budget`, `bug` or `red-check-exempt` label starts a new run,
  which cancels the older one.
  Any other label starts a run whose jobs all skip, so it never cancels the gate.

## Merging

Merge with a comment on the PR: `@autocraft merge`. For parser, GPU, concurrency and CI changes, use
`@autocraft review and merge`, so a review runs first.

- AutoCraft puts approved PRs in cars: integration PRs on `integration-<repo>-<date>-<n>` branches.
  A car runs the **full** gate (all tests and all lint, not only the affected crates) on the merged
  tree, and `main` is fast-forwarded to a green car's tip. SonarCloud does not run on cars.
- With the train empty, a lone PR whose head is on top of `main` lands on its own PR gate, which is
  affected-only. `main`'s full gate after every push is the backstop for that, and for anyone who
  presses the merge button.
- A red car may get a fix commit from AutoCraft's CI-fix task; that fix lands with the car and is
  reviewed only after the merge.
- Pressing the merge button moves `main` under the train, which rebuilds every car. Avoid it except
  for break-glass below.

## Flaky tests

On pull requests and cars, nextest retries a failing test once (profile `ci-retry`). `main`, the
nightly run and manual runs do not retry. Every test that passes only on a retry, and every gate leg
that passes only when AutoCraft or a person re-runs it, is recorded by the `flaky-report` job: one
open issue titled `flaky: <binary> <test>` (label `ci-failure`) per test, with a comment per
occurrence. Treat each as a suspected race in the product, not in the test; close the issue with the
fix.

## Break-glass: the train is stuck

If a car has been red or paused for more than 2 hours (for example, waiting for a free task runner)
and a PR must land:

1. Comment `@autocraft hold` on the PRs of the stuck car, so the train stops rebuilding them.
2. On the urgent PR, add the `full-ci` label and bring it up to date: `gh pr update-branch <N>`.
   The update runs the full gate on the PR.
3. When `ci / required` is green, press the merge button.
4. `main`'s full gate runs on the push. Watch it, then `@autocraft resume` the held PRs.

## Reverting

Open a revert PR (`git revert <merge commit>`, or GitHub's Revert button) and merge it with
`@autocraft merge`. While `main` is red, a PR that fixes it goes to the front of the queue and rides
in a car of its own, so it lands in about one car's CI time. If the train itself is stuck, use
break-glass.

## Watching CI

There is no separate CI-health job: CI logic stays in the shared craft-common-actions workflows.
A red run on `main` opens or comments on a `<workflow> is failing on main` issue (label `ci-failure`,
`failure-issue.yml`).
The open flaky tests are `gh issue list --label ci-failure --search 'flaky: in:title'`.
