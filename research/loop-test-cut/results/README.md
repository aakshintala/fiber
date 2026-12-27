# Raw results

The answer and the tables are in [the parent README](../README.md).

- `baseline.tsv`: one build and run of each set on the unchanged base.
- `results.tsv`: for each fix and set, the tests run, whether it was caught, the
  tests that failed twice and once (`;` between names), build and run seconds,
  and the base lines the reversal changed.
- `unbuildable.tsv`: every commit passed over, with the reason. It holds more
  than the ones that did not build.
