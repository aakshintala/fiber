# Raw results

The answer and the tables are in [the parent README](../README.md).

- `baseline.tsv`: one build and run of each set on the unchanged base.
- `results.tsv`: for each fix and set, the tests run, whether it was caught, the
  tests that failed twice and once (`;` between names), build and run seconds,
  and the base lines the reversal changed.
- `unbuildable.tsv`: every commit passed over, with the reason. It holds more
  than the ones that did not build.

## Breaking-edit evidence

[breaking.tsv](breaking.tsv) pairs the 200 sampled edits and outcomes from
[run 52027227484](https://github.com/aakshintala/fiber/actions/runs/52027227484)
at PR 6765 head `612337cae874c5a0f91d7da3b48feaaa0692e1ae`. The raw sample,
draw, mutant lists, times and per-shard outcomes are kept on branch
`data/t-2281-run-52027227484` of `aakshintala/fiber`, commit `c8881435d1d2`,
under `research/loop-test-cut/results/breaking/`. Build logs, debug logs,
diffs and `smaller-loop.tar` (558 MB total) were only in GitHub's artifacts,
which expire. The raw outcome files also contain non-sample outcomes.

## Past-bug sources

The classifications in the parent report use each fix's issue and PR:

| Fix | Issue | PR |
| --- | --- | --- |
| `05b03a286` | [#4361](https://github.com/aakshintala/fiber/issues/4361) | [#4768](https://github.com/aakshintala/fiber/pull/4768) |
| `0678694ec` | [#4240](https://github.com/aakshintala/fiber/issues/4240) | [#4368](https://github.com/aakshintala/fiber/pull/4368) |
| `0b2ed840a` | [#6126](https://github.com/aakshintala/fiber/issues/6126) | [#6202](https://github.com/aakshintala/fiber/pull/6202) |
| `2358cc25f` | [#6210](https://github.com/aakshintala/fiber/issues/6210) | [#6225](https://github.com/aakshintala/fiber/pull/6225) |
| `53ca826c1` | [#5933](https://github.com/aakshintala/fiber/issues/5933) | [#6024](https://github.com/aakshintala/fiber/pull/6024) |
| `560e562de` | [#6383](https://github.com/aakshintala/fiber/issues/6383) | [#6427](https://github.com/aakshintala/fiber/pull/6427) |
| `5948f6e0a` | [#6423](https://github.com/aakshintala/fiber/issues/6423) | [#6428](https://github.com/aakshintala/fiber/pull/6428) |
| `6d9b71f48` | [#6422](https://github.com/aakshintala/fiber/issues/6422) | [#6458](https://github.com/aakshintala/fiber/pull/6458) |
| `7a5a97ca7` | [#5959](https://github.com/aakshintala/fiber/issues/5959) | [#5971](https://github.com/aakshintala/fiber/pull/5971) |
| `7cbb32c3a` | [#6128](https://github.com/aakshintala/fiber/issues/6128) | [#6163](https://github.com/aakshintala/fiber/pull/6163) |
| `85844483b` | [#6114](https://github.com/aakshintala/fiber/issues/6114) | [#6147](https://github.com/aakshintala/fiber/pull/6147) |
| `8bf7144b7` | [#6240](https://github.com/aakshintala/fiber/issues/6240) | [#6352](https://github.com/aakshintala/fiber/pull/6352) |
| `8dbc73ba0` | [#5927](https://github.com/aakshintala/fiber/issues/5927) | [#5978](https://github.com/aakshintala/fiber/pull/5978) |
| `904536530` | [#5969](https://github.com/aakshintala/fiber/issues/5969) | [#5981](https://github.com/aakshintala/fiber/pull/5981) |
| `997a0759a` | [#6144](https://github.com/aakshintala/fiber/issues/6144) | [#6177](https://github.com/aakshintala/fiber/pull/6177) |
| `9b3142e63` | [#3988](https://github.com/aakshintala/fiber/issues/3988) | [#4007](https://github.com/aakshintala/fiber/pull/4007) |
| `a5d5869d7` | [#6467](https://github.com/aakshintala/fiber/issues/6467) | [#6648](https://github.com/aakshintala/fiber/pull/6648) |
| `d2b18fd1d` | [#4774](https://github.com/aakshintala/fiber/issues/4774) | [#4819](https://github.com/aakshintala/fiber/pull/4819) |
| `dfce9db9f` | [#6130](https://github.com/aakshintala/fiber/issues/6130) | [#6171](https://github.com/aakshintala/fiber/pull/6171) |
| `ee713baf6` | [#6124](https://github.com/aakshintala/fiber/issues/6124) | [#6184](https://github.com/aakshintala/fiber/pull/6184) |
